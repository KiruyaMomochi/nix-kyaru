{ config
, lib
, pkgs
, ...
}:
with lib;
let
  cfg = config.kyaru.desktop;
in
{
  options.kyaru.desktop = {
    enable = mkEnableOption "Kiruya's desktop environment";
    environment = mkOption {
      type = with types; nullOr (enum [ "gnome" "kde" ]);
      default = "kde";
      description = "Environment to use";
    };
    # Installed next to `environment`, picked at the SDDM session menu.
    hyprland.enable = mkEnableOption "Hyprland session (UWSM)";
    hotaru.enable = mkEnableOption "Hotaru on-screen keyboard addon for fcitx5 (desktop, lock screen, and SDDM greeter)";
    kmscon.enable = mkOption {
      type = types.bool;
      default = true;
      description = "Replace kernel VT with kmscon + native librime IME";
    };
  };

  config =
    mkIf cfg.enable (mkMerge [
      {
        boot.supportedFilesystems = [ "ntfs" ];

        # Enable the X11 windowing system.
        services.xserver.enable = true;

        # Fix GTK themes are not applied in Wayland applications
        programs.dconf.enable = true;
        # programs.sway.enable = true;
        # programs.hyprland.enable = true;

        # screenshot
        xdg.portal.wlr.enable = true;

        console = {
          # font = "Lat2-Terminus16";
          # keyMap = "us";
          useXkbConfig = true; # use xkbOptions in tty.
        };
        # Configure keymap in X11
        # services.xserver.layout = "us";
        # services.xserver.xkbOptions = {
        #   "eurosign:e";
        #   "caps:escape" # map caps to escape.
        # };

        # Enable sound with pipewire.
        # Remove sound.enable or turn it off if you had it set previously, it seems to cause conflicts with pipewire
        # sound.enable = false;
        # rtkit is optional but recommended
        security.rtkit.enable = true;
        services.pipewire = {
          enable = true;
          alsa.enable = true;
          alsa.support32Bit = true;
          pulse.enable = true;
        };

        # Enable CUPS to print documents.
        # services.printing.enable = true;

        # Enable touchpad support (enabled default in most desktopManager).
        services.libinput.enable = true;
        services.openssh.settings.X11Forwarding = true;
        services.xrdp.openFirewall = true;

        programs.firejail.enable = true;
        programs.firejail.wrappedBinaries = { };

        environment.sessionVariables.NIXOS_OZONE_WL = "1";

        environment.systemPackages = with pkgs; [
          telegram-desktop
          librime
          ddcutil
        ] ++ (optional config.virtualisation.libvirtd.enable virt-manager);

        networking.networkmanager.enable = mkDefault true; # Easiest to use and most distros use this by default.
        networking.networkmanager.dns = "systemd-resolved";
        services.resolved.enable = true;

        # VMWare fix
        boot.kernelParams = mkIf config.virtualisation.vmware.host.enable [
          "ibt=off"
        ];

        # Select internationalisation properties.
        i18n.supportedLocales = [ "all" ];
        i18n.inputMethod = {
          type = "fcitx5";
          enable = true;
          fcitx5.waylandFrontend = true;

          fcitx5.addons = with pkgs; [
            fcitx5-chewing
            fcitx5-rime
            fcitx5-mozc
          ];
        };
        fonts.packages = with pkgs; [
          noto-fonts
          noto-fonts-cjk-sans
          noto-fonts-cjk-serif
          noto-fonts-color-emoji
          liberation_ttf
          monaspace
          sarasa-gothic
          roboto
          nerd-fonts.monaspace
          kyaru.maple-mono-nf-tc
        ];
        fonts.fontconfig.defaultFonts = {
          monospace = [
            "Maple Mono NF TC"
            "Sarasa Mono TC"
          ];
        };
        fonts.fontDir.enable = true;
        fonts.enableDefaultPackages = true;

        virtualisation.libvirtd = {
          qemu = {
            swtpm.enable = true;
          };
        };
        virtualisation.vmware.host = {
          extraPackages = with pkgs; [ ntfs3g ];
          extraConfig = ''
            # Allow unsupported device's OpenGL and Vulkan acceleration for guest vGPU
            mks.gl.allowUnsupportedDrivers = "TRUE"
            mks.vk.allowUnsupportedDevices = "TRUE"
          '';
        };

        environment.etc = mkIf config.virtualisation.libvirtd.enable {
          "ovmf/edk2-x86_64-secure-code.fd" = {
            source = config.virtualisation.libvirtd.qemu.package + "/share/qemu/edk2-x86_64-secure-code.fd";
          };
          "ovmf/edk2-i386-vars.fd" = {
            source = config.virtualisation.libvirtd.qemu.package + "/share/qemu/edk2-i386-vars.fd";
          };
        };

        # DDC
        hardware.i2c.enable = true;
        # boot.extraModulePackages = [ config.boot.kernelPackages.ddcci-driver ];
        # boot.kernelModules = [ "ddcci_backlight" ];

        programs.nix-ld.enable = true;

        # rclone mounts (onedrive-rclone allowOther) need this
        programs.fuse.userAllowOther = true;

        programs.localsend.enable = true;

        # Unified user configuration for desktop environment
        users.users.kyaru = {
          isNormalUser = true;
          shell = pkgs.nushell;
          description = "百地 希留耶";
          extraGroups = [ "wheel" "networkmanager" ]
            ++ optionals config.programs.wireshark.enable [ "wireshark" ]
            ++ optionals config.virtualisation.docker.enable [ "docker" ]
            ++ optionals config.virtualisation.podman.enable [ "podman" ]
            ++ optionals config.virtualisation.libvirtd.enable [ "libvirtd" ]
            ++ optionals config.hardware.sane.enable [ "scanner" "lp" ]
            ++ optionals config.hardware.i2c.enable [ "i2c" ];
        };

        nix.settings.trusted-users = [ "kyaru" ];
      }
      (mkIf (cfg.environment == "gnome") {
        # GNOME
        services.xserver.displayManager.gdm.enable = true;
        services.xserver.desktopManager.gnome.enable = true;

        # programs.sway.enable = true;
        services.xrdp.defaultWindowManager = mkDefault "gnome-session";
      })
      (mkIf (cfg.environment == "kde") {
        # KDE
        services.desktopManager.plasma6.enable = lib.mkDefault true;
        services.displayManager.sddm.enable =
          true;
        programs.partition-manager.enable = true;

        services.xrdp.defaultWindowManager = mkDefault
          "startplasma-x11";
      })
      (mkIf cfg.hyprland.enable {
        programs.hyprland = {
          enable = true;
          withUWSM = true;
        };
        # Bar, notifications, launcher and control center (formerly DankMaterialShell).
        # Started only in the uwsm Hyprland session, not under Plasma.
        programs.dux-shell = {
          enable = true;
          # Not wayland-session@: that target is ordered before graphical-session.target,
          # while dms.service is After=graphical-session.target -> ordering cycle, job dropped.
          systemd.target = "wayland-session-xdg-autostart@hyprland.desktop.target";
        };
        # The Hyprland portal only does screenshots/screencast; file chooser etc. come from KDE's.
        xdg.portal.config.hyprland.default = [ "hyprland" "kde" ];
        # DMS's own greeter instead of SDDM, so login matches the desktop (wallpaper, colours).
        services.displayManager.sddm.enable = mkForce false;
        services.displayManager.dux-greeter = {
          enable = true;
          compositor.name = "hyprland";
          configHome = config.users.users.kyaru.home;
        };
        # Chrome's accent is its own Material You seed, not GTK's. DMS writes the seed through
        # a matugen template (homeModules/hyprland); Chrome reads it on start or chrome://policy reload.
        systemd.tmpfiles.rules = [
          "L+ /etc/opt/chrome/policies/managed/dms-theme.json - - - - ${config.users.users.kyaru.home}/.config/dms/chrome-policy.json"
        ];
      })
      (mkIf cfg.kmscon.enable {
        services.kmscon = {
          enable = true;
          package = mkDefault pkgs.kyaru.kmscon-rime;
          useXkbConfig = mkDefault true;
          # Isolate LevelDB userdb locks per VT (e.g. tty3 vs tty4).
          extraOptions = mkDefault "--ime-user-dir /var/lib/kmscon/rime-%I";
          config = {
            hwaccel = mkDefault true;
            ime = mkDefault true;
            font-name = mkDefault "Maple Mono NF TC";
            palette = mkDefault "custom";
            palette-background = mkDefault "22, 16, 20";
            palette-foreground = mkDefault "226, 214, 220";
            palette-black = mkDefault "34, 26, 31";
            palette-red = mkDefault "196, 92, 110";
            palette-green = mkDefault "138, 170, 140";
            palette-yellow = mkDefault "214, 172, 128";
            palette-blue = mkDefault "124, 136, 184";
            palette-magenta = mkDefault "176, 110, 140";
            palette-cyan = mkDefault "118, 166, 172";
            palette-light-grey = mkDefault "200, 186, 194";
            palette-dark-grey = mkDefault "92, 76, 86";
            palette-light-red = mkDefault "232, 128, 146";
            palette-light-green = mkDefault "170, 200, 168";
            palette-light-yellow = mkDefault "236, 202, 160";
            palette-light-blue = mkDefault "160, 172, 216";
            palette-light-magenta = mkDefault "214, 150, 182";
            palette-light-cyan = mkDefault "156, 200, 204";
            palette-white = mkDefault "244, 236, 240";
          };
        };
        systemd.services."kmsconvt@".serviceConfig.StateDirectory = "kmscon";
      })
      (mkIf cfg.hotaru.enable {
        # The on-screen keyboard lives inside fcitx5, so KWin's single input
        # method slot stays Fcitx 5 across the desktop and lock screen alike.
        i18n.inputMethod.fcitx5.addons = [ pkgs.kyaru.fcitx5-hotaru ];

        # Grant the active seat user access to /dev/uinput (for Ctrl/Alt chords)
        # and to direct touchscreens (so hotaru can tell a tap from a scroll
        # while hidden on an already-focused field). Must sort before systemd's
        # 73-seat-late.rules, which runs RUN{builtin}+="uaccess" on TAG=="uaccess".
        services.udev.packages = [
          (pkgs.writeTextFile {
            name = "hotaru-udev-rules";
            destination = "/etc/udev/rules.d/70-hotaru.rules";
            text = ''
              KERNEL=="uinput", SUBSYSTEM=="misc", TAG+="uaccess"
              SUBSYSTEM=="input", KERNEL=="event*", ENV{ID_INPUT_TOUCHSCREEN}=="1", TAG+="uaccess"
            '';
          })
        ];

        # SDDM's Wayland greeter runs its own KWin as the sddm user without an
        # input method by default; attach the same fcitx5 launcher so password
        # entry works before the first login too.
        services.displayManager.sddm.wayland.compositorCommand =
          mkIf (config.services.displayManager.sddm.enable && config.services.displayManager.sddm.wayland.compositor == "kwin")
            (mkForce (concatStringsSep " " [
              "${getBin pkgs.kdePackages.kwin}/bin/kwin_wayland"
              "--no-global-shortcuts"
              "--no-kactivities"
              "--no-lockscreen"
              "--locale1"
              "--inputmethod"
              "${config.i18n.inputMethod.package}/libexec/fcitx5-wayland-launcher"
            ]));
      })
    ]);
}
