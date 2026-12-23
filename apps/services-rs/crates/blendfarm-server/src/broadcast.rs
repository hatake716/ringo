use socket2::{Domain, Protocol, Socket, Type};
use std::net::{Ipv4Addr, SocketAddrV4, UdpSocket};
use std::os::unix::io::AsRawFd;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Duration;

const BROADCAST_INTERVAL: Duration = Duration::from_millis(1500);

/// Enumerate broadcast addresses of UP+RUNNING IPv4 non-loopback interfaces using AF_INET ioctl
/// (avoids AF_NETLINK which systemd `RestrictAddressFamilies=AF_UNIX AF_INET AF_INET6` blocks).
pub fn ipv4_broadcast_targets() -> Vec<Ipv4Addr> {
    let mut out = Vec::new();
    let sock = match UdpSocket::bind("0.0.0.0:0") {
        Ok(s) => s,
        Err(_) => return vec![Ipv4Addr::BROADCAST],
    };
    let fd = sock.as_raw_fd();
    let mut buf = vec![0u8; 8192];
    #[repr(C)]
    struct IfConfRaw {
        ifc_len: libc::c_int,
        ifc_buf: *mut libc::c_char,
    }
    let mut ifc = IfConfRaw {
        ifc_len: buf.len() as libc::c_int,
        ifc_buf: buf.as_mut_ptr() as *mut libc::c_char,
    };
    let rc = unsafe { libc::ioctl(fd, libc::SIOCGIFCONF as _, &mut ifc) };
    if rc < 0 || ifc.ifc_len <= 0 {
        return vec![Ipv4Addr::BROADCAST];
    }

    let count = (ifc.ifc_len as usize) / std::mem::size_of::<libc::ifreq>();
    let ifreqs =
        unsafe { std::slice::from_raw_parts(buf.as_ptr() as *const libc::ifreq, count) };

    for req in ifreqs {
        let mut flags_req: libc::ifreq = unsafe { std::mem::zeroed() };
        flags_req.ifr_name = req.ifr_name;
        if unsafe { libc::ioctl(fd, libc::SIOCGIFFLAGS as _, &mut flags_req) } < 0 {
            continue;
        }
        let flags = unsafe { flags_req.ifr_ifru.ifru_flags } as i32;
        if (flags & libc::IFF_UP) == 0
            || (flags & libc::IFF_RUNNING) == 0
            || (flags & libc::IFF_LOOPBACK) != 0
        {
            continue;
        }
        if (flags & libc::IFF_BROADCAST) != 0 {
            let mut brd_req: libc::ifreq = unsafe { std::mem::zeroed() };
            brd_req.ifr_name = req.ifr_name;
            if unsafe { libc::ioctl(fd, libc::SIOCGIFBRDADDR as _, &mut brd_req) } == 0 {
                let sa = unsafe { brd_req.ifr_ifru.ifru_broadaddr };
                if sa.sa_family as i32 == libc::AF_INET {
                    let sin: libc::sockaddr_in = unsafe { std::mem::transmute(sa) };
                    let ip = Ipv4Addr::from(u32::from_be(sin.sin_addr.s_addr));
                    if !out.contains(&ip) {
                        out.push(ip);
                    }
                }
            }
        }
    }

    if out.is_empty() {
        out.push(Ipv4Addr::BROADCAST);
    }
    out
}

pub fn run_broadcaster(
    running: Arc<AtomicBool>,
    machine_name: String,
    tcp_port: u16,
    broadcast_port: u16,
) {
    let Ok(socket) = Socket::new(Domain::IPV4, Type::DGRAM, Some(Protocol::UDP)) else {
        eprintln!("Failed to create UDP broadcast socket");
        return;
    };
    let _ = socket.set_reuse_address(true);
    let _ = socket.set_broadcast(true);
    let bind_addr = SocketAddrV4::new(Ipv4Addr::UNSPECIFIED, broadcast_port);
    if let Err(e) = socket.bind(&bind_addr.into()) {
        eprintln!("Failed to bind UDP broadcast port {broadcast_port}: {e}");
        return;
    }
    let udp: UdpSocket = socket.into();
    let payload = format!("BLENDFARM||||{machine_name}||||{tcp_port}");
    let mut last_err: Option<String> = None;

    while running.load(Ordering::SeqCst) {
        let targets = ipv4_broadcast_targets();
        let mut any_ok = false;
        let mut cur_err: Option<String> = None;
        for ip in targets {
            let dest = SocketAddrV4::new(ip, broadcast_port);
            match udp.send_to(payload.as_bytes(), dest) {
                Ok(_) => any_ok = true,
                Err(e) => {
                    if cur_err.is_none() {
                        cur_err = Some(e.to_string());
                    }
                }
            }
        }
        if any_ok {
            if last_err.take().is_some() {
                println!("UDP broadcast recovered");
            }
        } else if let Some(err) = cur_err {
            if last_err.as_deref() != Some(err.as_str()) {
                println!("Failed to send broadcast due to: {err}");
                last_err = Some(err);
            }
        }
        let step = Duration::from_millis(100);
        let mut waited = Duration::ZERO;
        while waited < BROADCAST_INTERVAL && running.load(Ordering::SeqCst) {
            std::thread::sleep(step);
            waited += step;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn broadcast_targets_non_empty() {
        let targets = ipv4_broadcast_targets();
        assert!(!targets.is_empty());
    }
}
