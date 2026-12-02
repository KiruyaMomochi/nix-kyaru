{ inputs, pkgs, ... }:
{
  imports = [
    ./hardware-configuration.nix
    ./fan.nix
    ./tablet-mode.nix
    inputs.nixos-hardware.nixosModules.gpd-pocket-4
  ];

  kyaru.enable = true;
  kyaru.desktop.enable = true;
  kyaru.theme = {
    primary = "#FFB499";
    accent = "#F296B6";
    kmsconPadding = 4;
  };
  kyaru.desktop.hotaru.enable = true;
  virtualisation.podman.enable = true;

  fileSystems = {
    "/".options = [ "compress=zstd" ];
    "/home".options = [ "compress=zstd" ];
    "/nix".options = [
      "compress=zstd"
      "noatime"
    ];
    "/swap".options = [ "noatime" ];
  };
  swapDevices = [
    {
      device = "/swap/swapfile";
      size = 16 * 1024;
    }
  ];

  # Plain systemd-boot for now; switch to lanzaboote once Secure Boot is set up.
  # timeout = 0 keeps the firmware BGRT untouched until early KMS (hold Space for boot menu).
  boot.loader.systemd-boot.enable = true;
  boot.loader.timeout = 0;
  boot.loader.efi.canTouchEfiVariables = true;
  boot.kernelPackages = pkgs.linuxPackages_latest;
  boot.initrd.kernelModules = [ "amdgpu" ];
  boot.kernelParams = [ "amdgpu.seamless=1" ];

  services.fwupd.enable = true;
  hardware.graphics.enable = true;
  hardware.bluetooth.enable = true;

  # Disable the internal camera port (0000:c7:00.0 port 4) by default for zero power draw
  # and uninterrupted D3cold sleep, avoiding 2ef4:5820 hinge-cable/reset flapping that kills
  # the shared xHCI controller (keyboard, touchpad, Bluetooth). Toggle live with `camera on|off`.
  services.udev.extraRules =
    let
      disableCameraPort = pkgs.writeShellScript "saren-disable-camera-port" ''
        for f in "$1"/usb*-port4/disable; do
          [ -w "$f" ] && echo 1 > "$f"
        done
        exit 0
      '';
    in
    ''
      ACTION=="add", SUBSYSTEM=="usb", KERNEL=="*-0:1.0", KERNELS=="0000:c7:00.0", RUN+="${disableCameraPort} /sys%p"
    '';

  # Pinned to what the installer assigned, so other modules can refer to it.
  users.users.kyaru.uid = 1000;
  users.users.kyaru.openssh.authorizedKeys.keys = [
    "ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIHt7EEGFGu0Yg/XlowRZugaAWaHtdwOwx52VH6/5Yzn9 kyaru@caon"
  ];

  time.timeZone = "Asia/Taipei";
  environment.systemPackages = [
    pkgs.nushell
    (pkgs.writeShellScriptBin "camera" ''
      set -euo pipefail
      port=(/sys/devices/pci0000:00/0000:00:08.3/0000:c7:00.0/usb*/*-0:1.0/usb*-port4/disable)
      case "''${1:-status}" in
        on)  echo 0 | sudo tee "''${port[0]}" >/dev/null && echo "camera: enabled" ;;
        off) echo 1 | sudo tee "''${port[0]}" >/dev/null && echo "camera: disabled (0mW)" ;;
        *)   [ "$(cat "''${port[0]}")" = "1" ] && echo "camera: off" || echo "camera: on" ;;
      esac
    '')
  ];
  programs.kdeconnect.enable = true;

  programs.steam = {
    enable = true;
  };

  system.stateVersion = "26.11";
}
