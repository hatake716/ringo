// SPDX-License-Identifier: GPL-2.0
// Pure `no_std`, allocation-free, panic-free Rust core for Ringo NET-RS:
// BORE-aware zero-copy packet band classifier for `sch_fq` (3 priority bands:
// 0 = low-latency/interactive, 1 = normal, 2 = bulk/background).

pub const DEFAULT_NET_BORE_FQ: u8 = 1;
pub const DEFAULT_NET_INTERACTIVE_BORE_MAX: u8 = 12;
pub const DEFAULT_NET_HEAVY_BORE_MIN: u8 = 22;
pub const DEFAULT_NET_SMALL_PKT_BYTES: u32 = 512;
pub const NET_UDP_INTERACTIVE_MAX_BYTES: u32 = 1_280;
pub const NET_TCP_ACK_MAX_BYTES: u32 = 96;
pub const NET_BULK_MIN_BYTES: u32 = 1_200;

/// Configuration snapshot for [`classify_fq_band`].
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub struct NetClassifierConfig {
    pub enabled: bool,
    pub interactive_bore_max: u8,
    pub heavy_bore_min: u8,
    pub small_pkt_bytes: u32,
}

impl NetClassifierConfig {
    pub const fn default_config() -> Self {
        Self {
            enabled: DEFAULT_NET_BORE_FQ != 0,
            interactive_bore_max: DEFAULT_NET_INTERACTIVE_BORE_MAX,
            heavy_bore_min: DEFAULT_NET_HEAVY_BORE_MIN,
            small_pkt_bytes: DEFAULT_NET_SMALL_PKT_BYTES,
        }
    }
}

/// Classifies an outgoing packet into `sch_fq` band `0`, `1`, or `2`.
///
/// Honors explicit DSCP markings (EF/CS6/CS7 -> 0, CS1/LE -> 2) and non-default
/// `SO_PRIORITY` bands, then promotes interactive low-BORE packets and pure TCP
/// ACKs to band 0 while demoting heavy-burst large MTU segments to band 2.
#[inline]
pub const fn classify_fq_band(
    base_band: u8,
    skb_len: u32,
    is_udp: bool,
    is_tcp: bool,
    dscp: u8,
    bore_score: u8,
    in_task: bool,
    cfg: &NetClassifierConfig,
) -> u8 {
    let clamped = if base_band > 2 { 2 } else { base_band };
    if !cfg.enabled {
        return clamped;
    }

    // Explicit DSCP markings take precedence.
    if dscp >= 46 {
        return 0; // EF (46), CS6 (48), CS7 (56)
    }
    if dscp == 8 || dscp == 1 {
        return 2; // CS1 (8), LE (1)
    }

    // Respect explicit user SO_PRIORITY mapping.
    if clamped != 1 {
        return clamped;
    }

    // Pure TCP ACK / tiny control segment -> band 0 to avoid ACK starvation.
    if is_tcp && skb_len <= NET_TCP_ACK_MAX_BYTES {
        return 0;
    }

    if in_task {
        // Interactive gaming / desktop / voice packets from low-BORE threads.
        if bore_score <= cfg.interactive_bore_max
            && (skb_len <= cfg.small_pkt_bytes
                || (is_udp && skb_len <= NET_UDP_INTERACTIVE_MAX_BYTES))
        {
            return 0;
        }
        // Bulk sustained uploads / builds from high-BORE threads.
        if bore_score >= cfg.heavy_bore_min && skb_len >= NET_BULK_MIN_BYTES {
            return 2;
        }
    }

    clamped
}

/// v4 flow-aware `sch_fq` band classifier using per-flow EWMA packet size.
///
/// Preserves DSCP, `SO_PRIORITY`, and pure TCP ACK (`<= 96B`) protection verbatim,
/// while preventing occasional small non-ACK tail segments inside a high-average
/// bulk transfer flow (`flow_avg_len >= NET_BULK_MIN_BYTES`) from stealing band 0
/// slots from truly interactive gaming/voice/compositor flows.
#[inline]
#[allow(clippy::too_many_arguments)]
pub const fn classify_fq_band_flow(
    base_band: u8,
    skb_len: u32,
    flow_avg_len: u32,
    is_udp: bool,
    is_tcp: bool,
    dscp: u8,
    bore_score: u8,
    in_task: bool,
    cfg: &NetClassifierConfig,
) -> u8 {
    let clamped = if base_band > 2 { 2 } else { base_band };
    if !cfg.enabled {
        return clamped;
    }
    if dscp >= 46 {
        return 0;
    }
    if dscp == 8 || dscp == 1 {
        return 2;
    }
    if clamped != 1 {
        return clamped;
    }
    if is_tcp && skb_len <= NET_TCP_ACK_MAX_BYTES {
        return 0;
    }
    if flow_avg_len >= NET_BULK_MIN_BYTES {
        if in_task && bore_score >= cfg.heavy_bore_min && skb_len >= NET_BULK_MIN_BYTES {
            return 2;
        }
        return clamped;
    }
    classify_fq_band(
        base_band, skb_len, is_udp, is_tcp, dscp, bore_score, in_task, cfg,
    )
}
