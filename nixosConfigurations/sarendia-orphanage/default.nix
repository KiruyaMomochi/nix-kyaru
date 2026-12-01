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
  boot.loader.systemd-boot.enable = true;
  boot.loader.efi.canTouchEfiVariables = true;
  boot.kernelPackages = pkgs.linuxPackages_latest;

  services.fwupd.enable = true;
  hardware.graphics.enable = true;
  hardware.bluetooth.enable = true;

  # Keep the integrated UVC camera (2ef4:5820) out of 2s USB autosuspend loops;
  # repeated resets trigger an AMD-Vi IO_PAGE_FAULT that kills xhci_hcd 0000:c7:00.0
  # along with the internal keyboard, touchpad, and Bluetooth on the same controller.
  services.udev.extraRules = ''
    ACTION=="add", SUBSYSTEM=="usb", ATTR{idVendor}=="2ef4", ATTR{idProduct}=="5820", ATTR{power/control}="on"
  '';

  # Pinned to what the installer assigned, so other modules can refer to it.
  users.users.kyaru.uid = 1000;
  users.users.kyaru.openssh.authorizedKeys.keys = [
    "ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIHt7EEGFGu0Yg/XlowRZugaAWaHtdwOwx52VH6/5Yzn9 kyaru@caon"
  ];

  time.timeZone = "Asia/Taipei";
  environment.systemPackages = with pkgs; [ nushell ];
  programs.kdeconnect.enable = true;

  programs.steam = {
    enable = true;
  };

  system.stateVersion = "26.11";
}
