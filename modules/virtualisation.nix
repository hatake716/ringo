# modules/virtualisation.nix — 仮想化: Docker・libvirt/KVM。

{ config, lib, pkgs, ringoInstall, ... }:

let
  sp = config.ringo.spMode;
  vCfg = sp.settings.virtualisation;
  gpuOn = sp.features.amdDualGpu;
  gpuCfg = sp.settings.amdDualGpu;
  gpuVendor = if gpuOn then gpuCfg.gpuVendor else "auto";
  cpuVendor = if gpuOn then gpuCfg.cpuVendor else "auto";
  effectivePassthroughPci =
    if vCfg.passthroughGpuPci != "" then vCfg.passthroughGpuPci
    else if gpuOn && gpuCfg.dualGpuEnable then gpuCfg.computeGpuPci
    else "";
  effectiveGpuAccel =
    if vCfg.gpuAccelMode != "auto" then vCfg.gpuAccelMode
    else if vCfg.win11VfioEnable && effectivePassthroughPci != "" then "vfio-passthrough"
    else "virgl-3d";
  effectiveRenderNode =
    if gpuOn && gpuCfg.displayGpuPci != "" then "/dev/dri/by-path/pci-${gpuCfg.displayGpuPci}-render"
    else "/dev/dri/renderD128";
  wantVfioRuntime = vCfg.win11VfioEnable && effectiveGpuAccel == "vfio-passthrough";

  vmShareMounts =
    if sp.features.extraStorage then
      builtins.filter (m:
        m.shareInVm
        && m.mountPoint != ""
        && (config.fileSystems ? ${m.mountPoint})
      ) sp.settings.extraStorage.mounts
    else
      [ ];

  shareNameForMount = mountPoint:
    let
      raw = baseNameOf mountPoint;
      cleaned = builtins.replaceStrings [ " " "/" "." ] [ "_" "_" "_" ] raw;
    in
    if cleaned == "" then "data" else cleaned;

  # 共有元が実ディスクとしてマウントされているかを、接続のたびに確かめる。
  checkMount = name: mount: pkgs.writeShellScript "win11-check-${name}-mount" ''
    exec ${pkgs.util-linux}/bin/findmnt -rn --mountpoint ${lib.escapeShellArg mount} \
      --source ${lib.escapeShellArg config.fileSystems.${mount}.device} >/dev/null
  '';
  # VM へ見せる共有。nofail のディスクが外れたとき、下の空ディレクトリに書き込ませない。
  win11Share = name: mount: {
    path = mount;
    "read only" = "no";
    "guest ok" = "no";
    "force user" = ringoInstall.userName;
    "wide links" = "no";
    "root preexec" = "${checkMount name mount}";
    "root preexec close" = "yes";
  };
  sambaDynamicShares = builtins.listToAttrs (map (m:
    let
      sName = shareNameForMount m.mountPoint;
    in
    {
      name = sName;
      value = win11Share sName m.mountPoint;
    }
  ) vmShareMounts);

  # GPU パフォーマンス設定と連動した汎用 VM ハードウェアアクセラレーション診断・適用ツール。
  vmGpuSetup = pkgs.writeShellApplication {
    name = "ringo-vm-gpu-setup";
    runtimeInputs = [ pkgs.coreutils pkgs.pciutils pkgs.libvirt pkgs.python3 ];
    text = ''
      cfg="/etc/ringo/vm-gpu-accel.json"
      mode="''${1:---status}"

      show_status() {
        echo "=== Ringo VM GPU ハードウェアアクセラレーション診断 ==="
        if [ -f "$cfg" ]; then
          python3 - "$cfg" <<'PY'
import json, os, glob, sys
with open(sys.argv[1], encoding="utf-8") as f:
    d = json.load(f)
mode_map = {
    "vfio-passthrough": "専用 GPU パススルー（VFIO + Looking Glass）",
    "virgl-3d": "ホスト GPU 共有 3D（VirtIO-GPU / VirGL / SPICE GL）",
    "none": "ソフトウェア描画（アクセラレーション無効）",
}
print(f"ホスト GPU ベンダー     : {d.get('gpuVendor', 'auto')} (デュアル GPU: {'有効' if d.get('dualGpuEnable') else '無効'})")
print(f"ホスト CPU ベンダー     : {d.get('cpuVendor', 'auto')}")
print(f"選択方式                : {d.get('requestedMode', 'auto')} -> 実効: {mode_map.get(d.get('effectiveMode'), d.get('effectiveMode'))}")
print(f"表示用レンダーノード    : {d.get('renderNode', '/dev/dri/renderD128')}")
print(f"VFIO 対象 PCI アドレス  : {d.get('passthroughGpuPci') or '(未指定 / 単体 GPU)'}")
print(f"Looking Glass 共有メモリ: {d.get('lookingGlassShmMiB', 128)} MiB")
print(f"GPU パフォーマンス連動  : {'有効' if d.get('syncGpuPerformanceProfile') else '無効'}")
iommu = glob.glob("/sys/kernel/iommu_groups/*")
renders = sorted(glob.glob("/dev/dri/renderD*"))
print(f"IOMMU グループ数        : {len(iommu)} ({'有効' if iommu else '無効または未検出'})")
print(f"検出レンダーノード      : {', '.join(renders) if renders else '(なし)'}")
PY
        else
          echo "設定ファイル ($cfg) が見つかりません。nixos-rebuild switch 後に再実行してください。"
        fi
        echo ""
        echo "--- 検出済み GPU (lspci) ---"
        lspci -Dnn | grep -iE 'vga|3d|display' || echo "(検出なし)"
      }

      show_xml_snippet() {
        python3 - "$cfg" <<'PY'
import json, os, sys
d = {}
if os.path.exists(sys.argv[1]):
    with open(sys.argv[1], encoding="utf-8") as f:
        d = json.load(f)
eff = d.get("effectiveMode", "virgl-3d")
rnode = d.get("renderNode", "/dev/dri/renderD128")
if not os.path.exists(rnode):
    rnode = "/dev/dri/renderD128"
pci = d.get("passthroughGpuPci", "")
shm_mib = int(d.get("lookingGlassShmMiB", 128))
if eff == "vfio-passthrough" and pci:
    parts = pci.replace(".", ":").split(":")
    if len(parts) == 4:
        dom, bus, slot, func = parts
    else:
        dom, bus, slot, func = "0000", "00", "00", "0"
    print(f"""<!-- VFIO 専用 GPU パススルー + Looking Glass ({shm_mib} MiB) -->
<hostdev mode='subsystem' type='pci' managed='yes'>
  <source>
    <address domain='0x{dom}' bus='0x{bus}' slot='0x{slot}' function='0x{func}'/>
  </source>
</hostdev>
<shmem name='looking-glass-win11'>
  <model type='ivshmem-plain'/>
  <size unit='M'>{shm_mib}</size>
</shmem>""")
elif eff == "virgl-3d":
    print(f"""<!-- ホスト GPU 共有 3D アクセラレーション (VirtIO-GPU / VirGL + SPICE GL) -->
<video>
  <model type='virtio' heads='1' primary='yes'>
    <acceleration accel3d='yes'/>
  </model>
</video>
<graphics type='spice'>
  <listen type='none'/>
  <gl enable='yes' rendernode='{rnode}'/>
</graphics>""")
else:
    print("<!-- ハードウェアアクセラレーション無効（標準 QXL / VirtIO 2D 描画） -->")
PY
      }

      apply_to_vm() {
        local vm_name="''${1:-}"
        if [ -z "$vm_name" ]; then
          echo "使い方: ringo-vm-gpu-setup --apply <libvirt-vm-name>" >&2
          exit 2
        fi
        local ts backup patched
        ts="$(date +%Y%m%d-%H%M%S)"
        backup="/tmp/''${vm_name}-backup-''${ts}.xml"
        patched="/tmp/''${vm_name}-patched-''${ts}.xml"
        virsh -c qemu:///system dumpxml "$vm_name" > "$backup"
        python3 - "$cfg" "$backup" "$patched" <<'PY'
import json, os, sys
from xml.etree import ElementTree as ET

with open(sys.argv[1], encoding="utf-8") as f:
    d = json.load(f)
tree = ET.parse(sys.argv[2])
root = tree.getroot()
devices = root.find("devices")
if devices is None:
    sys.exit("XML に <devices> が見つかりません")

eff = d.get("effectiveMode", "virgl-3d")
rnode = d.get("renderNode", "/dev/dri/renderD128")
if not os.path.exists(rnode):
    rnode = "/dev/dri/renderD128"
pci = d.get("passthroughGpuPci", "")
shm_mib = int(d.get("lookingGlassShmMiB", 128))

if eff == "virgl-3d":
    video = devices.find("video")
    if video is None:
        video = ET.SubElement(devices, "video")
    model = video.find("model")
    if model is None:
        model = ET.SubElement(video, "model")
    model.set("type", "virtio")
    model.set("heads", "1")
    accel = model.find("acceleration")
    if accel is None:
        accel = ET.SubElement(model, "acceleration")
    accel.set("accel3d", "yes")

    spice = devices.find("graphics[@type='spice']")
    if spice is None:
        spice = ET.SubElement(devices, "graphics", {"type": "spice"})
    for attr in ("port", "autoport", "listen"):
        spice.attrib.pop(attr, None)
    for child in list(spice):
        if child.tag == "listen":
            spice.remove(child)
    ET.SubElement(spice, "listen", {"type": "none"})
    gl = spice.find("gl")
    if gl is None:
        gl = ET.SubElement(spice, "gl")
    gl.set("enable", "yes")
    gl.set("rendernode", rnode)
elif eff == "vfio-passthrough":
    if not pci:
        sys.exit("VFIO パススルー対象の PCI アドレスが未設定です。SPモード設定を確認してください。")
    parts = pci.replace(".", ":").split(":")
    if len(parts) != 4:
        sys.exit(f"PCI アドレス形式が不正です: {pci}")
    dom, bus, slot, func = [f"0x{p}" for p in parts]
    already = False
    for hd in devices.findall("hostdev[@type='pci']"):
        addr = hd.find("source/address")
        if addr is not None and (
            addr.get("domain"), addr.get("bus"), addr.get("slot"), addr.get("function")
        ) == (dom, bus, slot, func):
            already = True
            break
    if not already:
        hd = ET.SubElement(devices, "hostdev", {"mode": "subsystem", "type": "pci", "managed": "yes"})
        src = ET.SubElement(hd, "source")
        ET.SubElement(src, "address", {"domain": dom, "bus": bus, "slot": slot, "function": func})
    shm = devices.find("shmem[@name='looking-glass-win11']")
    if shm is None:
        shm = ET.SubElement(devices, "shmem", {"name": "looking-glass-win11"})
        ET.SubElement(shm, "model", {"type": "ivshmem-plain"})
    size = shm.find("size")
    if size is None:
        size = ET.SubElement(shm, "size", {"unit": "M"})
    size.set("unit", "M")
    size.text = str(shm_mib)
else:
    for video in devices.findall("video"):
        for accel in video.findall("model/acceleration"):
            accel.set("accel3d", "no")
    for spice in devices.findall("graphics[@type='spice']"):
        gl = spice.find("gl")
        if gl is not None:
            gl.set("enable", "no")

tree.write(sys.argv[3], encoding="unicode")
PY
        virt-xml-validate "$patched" domain
        virsh -c qemu:///system define "$patched"
        echo "VM '$vm_name' へ GPU アクセラレーション設定を適用しました（バックアップ: $backup）。"
      }

      case "$mode" in
        --status)
          show_status
          ;;
        --xml-snippet)
          show_xml_snippet
          ;;
        --apply)
          apply_to_vm "''${2:-}"
          ;;
        *)
          echo "使い方: ringo-vm-gpu-setup [--status | --xml-snippet | --apply <vm-name>]" >&2
          exit 2
          ;;
      esac
    '';
  };

  vmGpuPerfHook = pkgs.writeShellScript "ringo-vm-gpu-perf-hook" ''
    set -u
    phase="''${2:-}"
    sub="''${3:-}"
    helper="/run/current-system/sw/bin/gpu-perf-mode"
    [ -x "$helper" ] || exit 0
    if [ "$phase" = "started" ] && [ "$sub" = "begin" ]; then
      "$helper" game >/dev/null 2>&1 || true
    elif [ "$phase" = "release" ] && [ "$sub" = "end" ]; then
      "$helper" idle >/dev/null 2>&1 || true
    fi
    exit 0
  '';
  win11Vfio = pkgs.writeShellApplication {
    name = "win11-vfio";
    runtimeInputs = [ pkgs.coreutils pkgs.kmod ];
    text = ''
      exec ${pkgs.localPackages.services-rs}/bin/win11-vfio "$@"
    '';
  };
  win11DeviceGuard = pkgs.runCommandCC "win11-device-open-guard" {
    buildInputs = [ pkgs.libbpf ];
  } ''
    mkdir -p "$out/lib"
    ${pkgs.llvmPackages.clang-unwrapped}/bin/clang -target bpf -g -O2 \
      -I${pkgs.lib.getDev pkgs.libbpf}/include -I${pkgs.linuxHeaders}/include \
      -c ${../vms/windows11/deny-device-open.bpf.c} -o "$out/lib/deny-device-open.bpf.o"
    $CC -Wall -Wextra -Werror -O2 -shared -fPIC \
      -DGUARD_OBJECT="\"$out/lib/deny-device-open.bpf.o\"" \
      ${../vms/windows11/device-open-guard.c} -lbpf -o "$out/lib/device-open-guard.so"
  '';
  releaseStrata = pkgs.writeShellScript "win11-release-idle-strata" ''
    set -eu
    runtime=/run/user/$(${pkgs.coreutils}/bin/id -u ${ringoInstall.userName})
    [ -S "$runtime/bus" ] || exit 0
    exec ${pkgs.util-linux}/bin/runuser -u ${ringoInstall.userName} -- \
      ${pkgs.coreutils}/bin/env -i HOME=/home/${ringoInstall.userName} XDG_RUNTIME_DIR="$runtime" \
      PATH=${pkgs.systemd}/bin:${pkgs.coreutils}/bin \
      ${pkgs.localPackages.strata}/bin/strata-release-for-win11
  '';
  releaseSd = pkgs.writeShellApplication {
    name = "win11-release-idle-sd";
    runtimeInputs = [ pkgs.coreutils ];
    text = ''
      export WIN11_DOCKER=${pkgs.docker}/bin/docker
      exec ${pkgs.localPackages.services-rs}/bin/win11-release-idle-sd "$@"
    '';
  };
  installSdHandoff = pkgs.writeShellScript "win11-install-sd-handoff" ''
    # root でユーザーのディレクトリに書き込まない。コンテナには Nix store が
    # 見えないため、シンボリックリンクではなく通常ファイルを原子的に配置する。
    exec ${pkgs.util-linux}/bin/runuser -u ${ringoInstall.userName} -- \
      ${pkgs.localPackages.services-rs}/bin/win11-install-sd-handoff \
      ${../vms/windows11/sd-handoff-extension.py}
  '';
  win11Gpu = pkgs.writeShellApplication {
    name = "win11-gpu";
    runtimeInputs = [ pkgs.libvirt pkgs.kmod pkgs.coreutils pkgs.lact pkgs.systemd ];
    text = ''
      export WIN11_DEVICE_OPEN_GUARD=${win11DeviceGuard}/lib/device-open-guard.so
      exec ${pkgs.localPackages.services-rs}/bin/win11-gpu --guard ${win11Vfio}/bin/win11-vfio --release-strata ${releaseStrata} --release-sd ${releaseSd}/bin/win11-release-idle-sd "$@"
    '';
  };
  win11GpuHook = pkgs.writeShellScript "win11-vfio-hook" ''
    export PATH=${lib.makeBinPath [ pkgs.systemd win11Gpu ]}
    exec ${pkgs.localPackages.services-rs}/bin/win11-qemu-hook "$@"
  '';
  win11GpuRules = pkgs.writeTextDir "lib/udev/rules.d/71-win11-gpu.rules" ''
    # ASRock の KMS だけを GNOME から除外する。renderD・ASUS 側には影響しない。
    SUBSYSTEM=="drm", KERNEL=="card[0-9]*", KERNEL!="card*-*", KERNELS=="0000:0b:00.0", ATTRS{vendor}=="0x1002", ATTRS{device}=="0x747e", ATTRS{subsystem_vendor}=="0x1849", ATTRS{subsystem_device}=="0x5324", TAG+="mutter-device-ignore"
    # ASRock までの経路 (ルートポート・カード内スイッチ・GPU・音声) を D3 へ落とさない。
    # VM 停止後にスイッチが D3hot から戻れず、GPU がバスから消えたため。
    SUBSYSTEM=="pci", KERNEL=="0000:00:03.1", ATTR{vendor}=="0x1022", ATTR{device}=="0x1483", ATTR{power/control}="on", ATTR{d3cold_allowed}="0"
    SUBSYSTEM=="pci", KERNEL=="0000:09:00.0", ATTR{vendor}=="0x1002", ATTR{device}=="0x1478", ATTR{power/control}="on", ATTR{d3cold_allowed}="0"
    SUBSYSTEM=="pci", KERNEL=="0000:0a:00.0", ATTR{vendor}=="0x1002", ATTR{device}=="0x1479", ATTR{power/control}="on", ATTR{d3cold_allowed}="0"
    SUBSYSTEM=="pci", KERNEL=="0000:0b:00.0", ATTR{vendor}=="0x1002", ATTR{device}=="0x747e", ATTR{power/control}="on", ATTR{d3cold_allowed}="0"
    SUBSYSTEM=="pci", KERNEL=="0000:0b:00.1", ATTR{vendor}=="0x1002", ATTR{device}=="0xab30", ATTR{power/control}="on", ATTR{d3cold_allowed}="0"
  '';
  win11GpuHookUpgrade = pkgs.writeShellApplication {
    name = "win11-gpu-hook-upgrade";
    runtimeInputs = [ pkgs.coreutils ];
    text = ''
      export WIN11_GPU_RULES=${win11GpuRules}/lib/udev/rules.d/71-win11-gpu.rules
      export WIN11_UDEVADM=${pkgs.systemd}/bin/udevadm
      exec ${pkgs.localPackages.services-rs}/bin/win11-gpu-hook-upgrade "$@"
    '';
  };
  # 管理者のパスワードなしで実行できるのは、この「win11 を起動する」だけ。
  # libvirt の管理接続そのもの (org.libvirt.unix.manage) を無認証にすると、
  # 強制停止や VM 定義の書き換えまで通ってしまう。
  # 引数は受け取らない。起動の可否は従来どおり prepare/begin のフックが決める。
  win11Start = pkgs.writeShellScript "win11-start" ''
    export LC_ALL=C
    exec ${pkgs.libvirt}/bin/virsh -c qemu:///system start win11
  '';
  win11LookingGlass = pkgs.writeShellApplication {
    name = "win11-looking-glass";
    runtimeInputs = [ pkgs.coreutils pkgs.libvirt pkgs.looking-glass-client pkgs.libnotify ];
    text = ''
      export WIN11_START_HELPER=${win11Start}
      exec ${pkgs.localPackages.services-rs}/bin/win11-looking-glass "$@"
    '';
  };
  win11Prepare = pkgs.writeShellApplication {
    name = "win11-prepare";
    runtimeInputs = [ pkgs.coreutils pkgs.libvirt ];
    text = ''
      exec ${pkgs.localPackages.services-rs}/bin/win11-prepare "$@"
    '';
  };
in
lib.mkIf sp.features.virtualisation {
  ## ---- Docker --------------------------------------------------------------

  virtualisation.docker = {
    enable = vCfg.dockerEnable;
    # SD は要求時にコンテナを起動する。ブート時は docker.socket のみ待機。
    # コンテナを restart policy でブート時に自動起動する場合は true に戻す。
    enableOnBoot = false;
  };

  ## ---- KVM カーネルモジュール最適化 (CPU ベンダー連動) ---------------------

  # AMD 環境では AVIC (Advanced Virtual Interrupt Controller) を、
  # Intel 環境ではネスト仮想化 (nested=1) を有効化して VM 性能を高める。
  boot.extraModprobeConfig =
    lib.optionalString ((cpuVendor == "amd" || cpuVendor == "auto") && vCfg.kvmAmdAvic) ''
      options kvm-amd avic=1
    ''
    + lib.optionalString ((cpuVendor == "intel" || cpuVendor == "auto") && vCfg.kvmIntelNested) ''
      options kvm-intel nested=1
    '';

  ## ---- VM GPU ハードウェアアクセラレーション連動設定 -----------------------

  environment.etc."ringo/vm-gpu-accel.json".text = builtins.toJSON {
    schemaVersion = 1;
    gpuVendor = gpuVendor;
    cpuVendor = cpuVendor;
    dualGpuEnable = gpuOn && gpuCfg.dualGpuEnable;
    requestedMode = vCfg.gpuAccelMode;
    effectiveMode = effectiveGpuAccel;
    renderNode = effectiveRenderNode;
    passthroughGpuPci = effectivePassthroughPci;
    lookingGlassShmMiB = vCfg.lookingGlassShmMiB;
    syncGpuPerformanceProfile = vCfg.syncGpuPerformanceProfile;
  };

  ## ---- Windows 11 専用 GPU -------------------------------------------------

  # ホスト起動時は通常ドライバに任せ、VFIO モード時のみ prepare/begin フックで
  # パススルー対象 GPU を vfio-pci へ切り替え、VM 停止後にホストへ戻す。
  boot.kernelParams = lib.optionals wantVfioRuntime [ "iommu=pt" "vfio_pci.disable_idle_d3=1" ];
  virtualisation.libvirtd.hooks.qemu.win11-vfio = lib.mkIf wantVfioRuntime win11GpuHook;
  virtualisation.libvirtd.hooks.qemu.ringo-gpu-perf = lib.mkIf vCfg.syncGpuPerformanceProfile vmGpuPerfHook;
  system.activationScripts.win11-sd-handoff = {
    deps = [ "users" ];
    text = "${installSdHandoff}";
  };
  # フックを置く libvirtd-config は実行後に inactive になり、libvirtd も
  # restartIfChanged=false のため、switch ではフックが置き換わらない。フックの
  # 配置だけを常駐 oneshot で行い、変更時に switch で再実行させる。
  systemd.services.win11-gpu-hook = {
    description = "Windows 11 用 libvirt フックの配置";
    wantedBy = [ "multi-user.target" ];
    after = [ "libvirtd-config.service" ];
    restartTriggers = [ win11GpuHook ];
    serviceConfig = {
      Type = "oneshot";
      RemainAfterExit = true;
      ExecStart = [
        "${pkgs.coreutils}/bin/install -d -m 0755 /var/lib/libvirt/hooks/qemu.d"
        "${pkgs.coreutils}/bin/ln -sfnT ${win11GpuHook} /var/lib/libvirt/hooks/qemu.d/win11-vfio"
      ];
    };
  };
  # VM が止まったら ASRock をホストへ戻す。libvirt のフックが release/end で起動する。
  # ホストの電源は切らない。ホスト自体の停止中は win11-gpu の側で何もせずに終わる。
  # Windows の再起動で止まった場合は、戻した後で VM を起動し直す (起動は数回まで試す)。
  # 返却の途中で止めないよう、switch では再起動しない。
  systemd.services.win11-gpu-return = {
    description = "Windows 11 停止後に ASRock GPU をホストへ戻す";
    after = [ "libvirtd.service" ];
    restartIfChanged = false;
    serviceConfig = {
      Type = "oneshot";
      ExecStart = "${win11Gpu}/bin/win11-gpu return";
      TimeoutStartSec = 600;
    };
  };
  # Windows の再起動を QEMU のイベントから見分け、返却後の起動し直しを予約する。
  # libvirt は再起動と終了を区別しない。この監視が動いていなければ、再起動は終了と
  # 同じ扱いになる (GPU はホストへ戻り、VM は起動し直されない)。
  systemd.services.win11-reboot-watch = {
    description = "Windows 11 の再起動の検出";
    wantedBy = [ "libvirtd.service" ];
    after = [ "libvirtd.service" ];
    path = [ pkgs.systemd ];
    serviceConfig = {
      Type = "notify";
      NotifyAccess = "all";
      Restart = "on-failure";
      RestartSec = "2s";
      ExecStart = "${pkgs.localPackages.services-rs}/bin/win11-reboot-watch";
    };
  };
  # ランチャーが `sudo -n` で呼ぶ。末尾の "" は引数つきの実行を許さない指定。
  security.sudo.extraRules = lib.mkAfter [{
    users = [ ringoInstall.userName ];
    runAs = "root";
    commands = [{
      command = ''${win11Start} ""'';
      options = [ "NOPASSWD" ];
    }];
  }];
  environment.etc."libvirt/win11-vfio".source = "${win11Vfio}/bin/win11-vfio";
  services.udev.packages = [ win11GpuRules ];
  # 他の未反映変更を切り替えず、同一のフック・ルールだけを限定反映できる。
  system.build.win11GpuRuntime = pkgs.linkFarm "win11-gpu-runtime" [
    { name = "bin/win11-gpu"; path = "${win11Gpu}/bin/win11-gpu"; }
    { name = "bin/win11-gpu-hook-upgrade"; path = "${win11GpuHookUpgrade}/bin/win11-gpu-hook-upgrade"; }
    { name = "bin/win11-release-idle-sd"; path = "${releaseSd}/bin/win11-release-idle-sd"; }
    { name = "bin/win11-install-sd-handoff"; path = installSdHandoff; }
    { name = "sd-handoff-extension.py"; path = ../vms/windows11/sd-handoff-extension.py; }
    { name = "qemu-hook"; path = win11GpuHook; }
    { name = "71-win11-gpu.rules"; path = "${win11GpuRules}/lib/udev/rules.d/71-win11-gpu.rules"; }
  ];

  ## ---- Looking Glass（画面転送は共有メモリ、入力はローカル SPICE） ----------

  # Looking Glass の入力拡張をパッケージへ反映。
  nixpkgs.overlays = [
    (_final: prev: {
      # 単独キーだけを扱う B7 に Ctrl 単独を渡す Shift 併用モードを追加。
      looking-glass-client = prev.looking-glass-client.overrideAttrs (old: {
        patches = (old.patches or [ ]) ++ [ ../pkgs/patches/looking-glass-shift-escape.patch ];
        postPatch = (old.postPatch or "") + ''
          cp ${../pkgs/patches/looking-glass-escape-chord.h} src/escape_chord.h
          ${prev.python3}/bin/python3 ${../tests/check_looking_glass_handlers.py} src/app.c src/escape_chord.h
          # Windows 側のアプリがまだ動いていない間に出る案内の箱 (Host Application
          # Not Running と SPICE の操作案内) を出さない。VM の起動直後は毎回この状態を
          # 通り、数秒で消える案内が起動のたびに出ていた。待つ間は SPICE の画面が映る。
          # 版の不一致の警告は残す。上流の書き方が変わったらビルドを止める。
          substituteInPlace src/main.c --replace-fail 'if (waitCount == 30)' 'if (false)'
        '';
        # 起動中の窓 (app_id は looking-glass-client) を Dock で Windows 11 の
        # ランチャーへ結び付ける。本体の .desktop も同じ StartupWMClass を名乗ると
        # GNOME Shell は ID の一致する本体側を取るので、本体側の宣言を外す。
        postInstall = (old.postInstall or "") + ''
          desktop=$out/share/applications/looking-glass-client.desktop
          grep -qx 'StartupWMClass=looking-glass-client' "$desktop"
          sed -i '/^StartupWMClass=/d' "$desktop"
        '';
      });
    })
  ];

  # KVMFR は必須ではない。まずは追加のカーネル変更・ホスト再起動が不要な
  # POSIX 共有メモリを使用する。0666 にはせず、VM ごとにファイルを分ける。
  environment.systemPackages = [
    vmGpuSetup
    win11Gpu
    win11LookingGlass
    win11Prepare
    (pkgs.makeDesktopItem {
      name = "win11-looking-glass";
      desktopName = "Windows 11 (Looking Glass)";
      comment = "パススルー GPU の画面を全画面で表示します。閉じても VM は終了しません。";
      exec = "${win11LookingGlass}/bin/win11-looking-glass --start";
      icon = "win11-looking-glass";
      # 窓の app_id。本体の .desktop からは同じ宣言を外してある (上の overlay)。
      startupWMClass = "looking-glass-client";
      categories = [ "System" "Emulator" ];
      terminal = false;
    })
    (pkgs.runCommand "win11-looking-glass-icon" { } ''
      install -Dm644 ${../vms/windows11/icon.svg} \
        $out/share/icons/hicolor/scalable/apps/win11-looking-glass.svg
    '')
  ];

  ## ---- libvirt / KVM (virt-manager から利用) -------------------------------

  virtualisation.libvirtd.enable = vCfg.libvirtEnable;
  # ホストの停止時は Windows に ACPI シャットダウンを送り、正常終了を待つ。既定の
  # suspend (managedsave) はパススルー中の GPU では失敗し、QEMU が SIGTERM で
  # 強制終了されるため。待機の上限は shutdownTimeout (既定 300 秒)。
  virtualisation.libvirtd.onShutdown = "shutdown";
  virtualisation.libvirtd.qemu.package = pkgs.qemu_kvm;
  # Windows 11 ゲスト等が要求する TPM エミュレーション。
  virtualisation.libvirtd.qemu.swtpm.enable = true;
  # virtiofs によるホスト・ゲスト間のファイル共有。
  virtualisation.libvirtd.qemu.vhostUserPackages = [ pkgs.virtiofsd ];
  # 単体 GPU 環境での VirtIO-GPU 3D (VirGL / SPICE GL) および VFIO 向けデバイス許可。
  virtualisation.libvirtd.qemu.verbatimConfig = lib.mkAfter ''
    cgroup_device_acl = [
      "/dev/null", "/dev/full", "/dev/zero",
      "/dev/random", "/dev/urandom",
      "/dev/ptmx", "/dev/kvm", "/dev/kqemu",
      "/dev/rtc", "/dev/hpet",
      "/dev/vfio/vfio",
      "/dev/dri/renderD128", "/dev/dri/renderD129",
      "/dev/dri/card0", "/dev/dri/card1"
    ]
  '';
  users.users.qemu-libvirtd.extraGroups = [ "video" "render" ];
  programs.virt-manager.enable = true;

  # libvirt 12.x の virt-secret-init-encryption.service は systemd-creds encrypt を
  # --with-key 無しで実行し、既定では鍵を TPM2 に閉じ込める。BIOS 更新でホスト TPM が
  # 変わると解錠できず (TPM key integrity check failed)、libvirtd が起動しなくなるため、
  # 上流の ExecStart を空文字でリセットし、TPM に依存しないホスト鍵 (--with-key=host) で
  # 暗号化する版へ置き換える (暗号化は維持)。既存の鍵は自動で変更しない。
  systemd.services.virt-secret-init-encryption.serviceConfig.ExecStart = [
    ""
    (pkgs.writeShellScript "virt-secret-init-encryption-host-key" ''
      set -euo pipefail
      umask 077
      dir=/var/lib/libvirt/secrets
      key="$dir/secrets-encryption-key"
      if [ -e "$key" ]; then
        exit 0
      fi
      ${pkgs.coreutils}/bin/mkdir -p "$dir"
      # 同じディレクトリの一時ファイルへ書き、ln (ハードリンク) で公開する。
      # ln は既存のパスを置き換えないので、存在確認後に他者が鍵を作っても上書きしない。
      # 途中で失敗しても trap が一時名を消し、不完全な鍵が本番パスに残らない。
      tmp="$(${pkgs.coreutils}/bin/mktemp "$dir/.secrets-encryption-key.XXXXXX")"
      trap '${pkgs.coreutils}/bin/rm -f "$tmp"' EXIT
      ${pkgs.coreutils}/bin/dd if=/dev/urandom bs=32 count=1 status=none \
        | ${pkgs.systemd}/bin/systemd-creds encrypt --with-key=host \
            --name=secrets-encryption-key - "$tmp"
      ${pkgs.coreutils}/bin/ln -T "$tmp" "$key"
    '')
  ];

  # 追加ストレージのうち「VM へ Samba 共有」が有効なマウントを libvirt NAT 側でのみ共有する。
  users.users.win11-share = {
    isSystemUser = true;
    group = "nogroup";
  };
  services.samba = {
    enable = vCfg.sambaShareEnable;
    nmbd.enable = false;
    winbindd.enable = false;
    settings = {
      global = {
        interfaces = "192.168.122.1/24";
        "bind interfaces only" = "yes";
        "hosts allow" = vCfg.sambaSubnet;
        "smb ports" = "445";
        "server min protocol" = "SMB3_00";
        "server smb encrypt" = "required";
        "disable netbios" = "yes";
        "load printers" = "no";
        "disable spoolss" = "yes";
        "valid users" = "win11-share";
      };
    } // sambaDynamicShares;
  };
  networking.firewall.interfaces.virbr0.allowedTCPPorts = lib.optionals vCfg.sambaShareEnable [ 445 ];
  systemd.services.samba-smbd = lib.mkIf vCfg.sambaShareEnable {
    wantedBy = lib.mkForce [ "sys-subsystem-net-devices-virbr0.device" ];
    bindsTo = [ "sys-subsystem-net-devices-virbr0.device" ];
    after = [ "sys-subsystem-net-devices-virbr0.device" ];
    # .device はブリッジの作成直後、IP の付与より先に active になる。
    # smbd は bind 先がないと panic するため、専用アドレスだけを待つ。
    # 物理 LAN やインターネットの接続待ちは不要。
    preStart = ''
      for ((attempt = 0; attempt < 100; attempt++)); do
        if ${pkgs.iproute2}/bin/ip -4 -o address show dev virbr0 to 192.168.122.1/32 \
          | ${pkgs.gnugrep}/bin/grep -q 'inet '; then
          exit 0
        fi
        ${pkgs.coreutils}/bin/sleep 0.1
      done
      echo "Samba: virbr0 has no 192.168.122.1 address yet; will retry" >&2
      exit 1
    '';
    serviceConfig = {
      Restart = "on-failure";
      RestartSec = "3s";
    };
  };

  # ゲストへの USB リダイレクト (SPICE)。
  virtualisation.spiceUSBRedirection.enable = true;
  # spice-autorandr は「SPICE ゲストの中で」解像度を追従させるサービスで、
  # 物理ホストであるこの機体では起動直後に終了するだけ (実測 5ms で dead)。
  # 必要になるのはゲスト側の構成なので、ここでは有効化しない。

  # UEFI ゲスト用の OVMF ファームウェアを慣習的なパスにも見せる
  # (Debian 系の定義済み VM XML がこのパスを参照するため)。
  systemd.tmpfiles.rules = [
    "f /run/lock/win11-gpu.lock 0644 root root -"
    "f /dev/shm/looking-glass-win11 0660 ${ringoInstall.userName} kvm -"
    "d /usr/share/OVMF 0755 root root - -"
    (("L+ /usr/share/OVMF/OVMF_CODE_4M.fd - - - - " + pkgs.OVMF.firmware))
    (("L+ /usr/share/OVMF/OVMF_CODE.fd - - - - " + pkgs.OVMF.firmware))
  ];

}
