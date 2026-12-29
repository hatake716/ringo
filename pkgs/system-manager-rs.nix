# システム管理・ファン制御・通信セキュリティ (Rust 版: desktop/ringo/apps/gtk-apps-rs/crates/system-manager)。
{
  pkgs,
  lib,
  localPackages,
  ...
}:

let
  macosDesktop = localPackages.ringo-schemas;
  glassSchemaDir = "${macosDesktop}/share/gnome-shell/extensions/desktop@ringo.local/schemas";
  appId = "io.github.hatake716.SystemManager";
  desktop = pkgs.makeDesktopItem {
    name = appId;
    desktopName = "システム管理";
    genericName = "System Manager";
    comment = "システム負荷、冷却、通信セキュリティ、AI の使用状況を確認";
    exec = "system-manager";
    icon = appId;
    categories = [ "System" "Monitor" ];
    keywords = [ "Hardware" "Fan" "Network" "Security" "GPU" "LLM" "htop" "Process" "プロセス" "ファンコントロール" "通信セキュリティ" ];
    terminal = false;
    startupNotify = true;
    startupWMClass = appId;
  };
  unitContent = ''
    # Fan Studio managed unit
    [Unit]
    Description=Fan Studio Daemon
    After=systemd-modules-load.service

    [Service]
    Type=simple
    ExecStart=@out@/bin/fan-studio-daemon
    ExecStopPost=@out@/bin/fan-studio-daemon --recover
    Restart=on-failure
    RestartSec=2
    TimeoutStopSec=8
    RuntimeDirectory=fan-studio
    RuntimeDirectoryMode=0750
    StateDirectory=fan-studio
    StateDirectoryMode=0700
    UMask=0077
    Group=wheel
    NoNewPrivileges=true
    ProtectSystem=strict
    ProtectHome=true
    ProtectKernelTunables=true
    ProtectKernelModules=true
    ProtectControlGroups=true
    PrivateTmp=true
    RestrictAddressFamilies=AF_UNIX
    CapabilityBoundingSet=
    ReadWritePaths=/sys/devices /var/lib/fan-studio /run/fan-studio

    [Install]
    WantedBy=multi-user.target
  '';
in
pkgs.stdenvNoCC.mkDerivation {
  pname = "system-manager-rs";
  version = "1.0.0";
  dontUnpack = true;

  nativeBuildInputs = [
    pkgs.wrapGAppsHook4
    pkgs.makeWrapper
    pkgs.desktop-file-utils
  ];

  buildInputs = [
    pkgs.adwaita-icon-theme
    pkgs.cairo
    pkgs.glib
    pkgs.glib-networking
    pkgs.gtk4
    pkgs.hicolor-icon-theme
    pkgs.libadwaita
    pkgs.librsvg
    pkgs.pango
  ];

  dontWrapGApps = true;

  installPhase = ''
    runHook preInstall

    mkdir -p "$out/share/fan-studio" "$out/bin"
    install -Dm644 ${../desktop/ringo/apps/system-manager/icon.svg} \
      "$out/share/icons/hicolor/scalable/apps/${appId}.svg"
    install -Dm644 ${desktop}/share/applications/${appId}.desktop \
      "$out/share/applications/${appId}.desktop"
    desktop-file-validate "$out/share/applications/${appId}.desktop"

    cat > "$out/share/fan-studio/fan-studio.service" <<'EOF'
    ${unitContent}
    EOF
    substituteInPlace "$out/share/fan-studio/fan-studio.service" \
      --replace-fail '@out@' "$out"

    runHook postInstall
  '';

  postFixup = ''
    ln -s ${localPackages.services-rs.groups.fan-studio}/bin/fan-studio-daemon "$out/bin/fan-studio-daemon"

    makeWrapper ${localPackages.gtk-apps-rs.apps.system-manager}/bin/fan-studio-setup-bin "$out/bin/fan-studio-setup" \
      --set-default FAN_STUDIO_UNIT_PATH "$out/share/fan-studio/fan-studio.service" \
      --set-default FAN_STUDIO_MODPROBE_BIN "${pkgs.kmod}/bin/modprobe" \
      --set-default FAN_STUDIO_SYSTEMCTL_BIN "${pkgs.systemd}/bin/systemctl"

    makeWrapper ${localPackages.gtk-apps-rs.apps.system-manager}/bin/system-manager-bin "$out/bin/system-manager" \
      --set-default DISABLE_LSFGVK 1 \
      --set-default DISABLE_LSFGVK_DUAL_GPU 1 \
      --set-default SYSTEM_MANAGER_FAN_SETUP "$out/bin/fan-studio-setup" \
      --set-default SYSTEM_MANAGER_AMDGPU_IDS "${pkgs.libdrm}/share/libdrm/amdgpu.ids" \
      --set-default SYSTEM_MANAGER_PCI_IDS "${pkgs.hwdata}/share/hwdata/pci.ids" \
      --set RINGO_DESKTOP_SCHEMA_DIR ${glassSchemaDir} \
      --prefix XDG_DATA_DIRS : "${macosDesktop}/share:${macosDesktop}/share/gsettings-schemas/${macosDesktop.name}" \
      --prefix PATH : ${lib.makeBinPath [ pkgs.coreutils pkgs.iproute2 pkgs.systemd pkgs.util-linux ]} \
      "''${gappsWrapperArgs[@]}"
  '';

  doInstallCheck = true;
  installCheckPhase = ''
    runHook preInstallCheck
    test -x "$out/bin/system-manager"
    test -x "$out/bin/fan-studio-setup"
    test -x "$out/bin/fan-studio-daemon"
    test -f "$out/share/fan-studio/fan-studio.service"
    grep -q "# Fan Studio managed unit" "$out/share/fan-studio/fan-studio.service"
    grep -aqF "RINGO_DESKTOP_SCHEMA_DIR=" "$out/bin/system-manager"
    grep -aqF "${glassSchemaDir}" "$out/bin/system-manager"
    "$out/bin/system-manager" --check > /dev/null
    runHook postInstallCheck
  '';

  passthru = {
    tests = localPackages.gtk-apps-rs.apps.system-manager.tests or { };
  };

  meta = {
    description = "システム監視、ファン制御、通信セキュリティ (Rust)";
    license = lib.licenses.mit;
    mainProgram = "system-manager";
    platforms = lib.platforms.linux;
  };
}
