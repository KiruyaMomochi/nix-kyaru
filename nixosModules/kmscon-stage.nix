{
  config,
  options,
  lib,
  pkgs,
  utils,
  ...
}:
let
  inherit (lib)
    concatStringsSep
     escapeShellArgs
    filterAttrs
    genList
    getExe
    hasInfix
    literalExpression
    mkDefault
    mkForce
    mkIf
    mkMerge
    mkOption
    optional
    optionals
    optionalString
    types
    ;

  cfg = config.kyaru.desktop.kmsconStage;
  kmsconCfg = config.services.kmscon;
  desktopsPkg = config.services.displayManager.sessionData.desktops;

  # Patch kmscon-rime so Alt+Left / Alt+Right wraps cleanly across tty1..tty<vtCount>
  # instead of jumping to dead kernel fbcon tty7 or tty24 (`src/uterm/vt.h:40`).
  kmsconPackage =
    if cfg.vtCount == 24 then
      cfg.kmsconBasePackage
    else
      cfg.kmsconBasePackage.overrideAttrs (old: {
        postPatch = (old.postPatch or "") + ''
          substituteInPlace src/uterm/vt.h \
            --replace-fail "#define MAX_VT 24" "#define MAX_VT ${toString cfg.vtCount}"
        '';
      });

  baseConfigDir = pkgs.writeTextFile {
    name = "kmscon-stage-base-config";
    destination = "/kmscon.conf";
    text =
      let
        mkKeyValue =
          k: v: if lib.isBool v then (optionalString (!v) "no-") + k else "${k}=${toString v}";
      in
      lib.generators.toKeyValue { inherit mkKeyValue; } (filterAttrs (_: v: v != null) kmsconCfg.config);
  };

  defaultGuiSessions =
    optionals config.programs.hyprland.enable [
      {
        key = "hyprland";
        label = "hyprland";
        desktopFile = "${desktopsPkg}/share/wayland-sessions/${
          if config.programs.hyprland.withUWSM then "hyprland-uwsm" else "hyprland"
        }.desktop";
      }
    ]
    ++ optionals config.services.desktopManager.plasma6.enable [
      {
        key = "plasma";
        label = "plasma";
        desktopFile = "${desktopsPkg}/share/wayland-sessions/plasma.desktop";
      }
    ];

  stageRuntimeConfig = pkgs.writeText "kmscon-stage-config.json" (
    builtins.toJSON (
      {
        inherit (config.networking) hostName;
        inherit (cfg) user vtCount oledBatteryBlack;
        nushellPath = "${pkgs.nushell}/bin/nu";
        sessions = cfg.guiSessions;
      }
      // lib.optionalAttrs (cfg.peersFile != null) {
        inherit (cfg) peersFile;
      }
    )
  );

  stageExe = getExe cfg.stagePackage;
  bgrtExe = "${cfg.bgrtDissolve.package}/bin/bgrt-dissolve";

  mkKmsconCommand =
    vtToken:
    concatStringsSep " " (
      [
        (getExe kmsconPackage)
        "--configdir"
        (if config.kyaru.theme.enable then "/run/machine-theme/kmscon/${vtToken}" else "${baseConfigDir}")
        "--vt=${vtToken}"
        "--silent"
        "--no-switchvt"
        "--no-reset-env"
        "--no-issue"
        "--asciicast="
        "--no-asciicast-loop"
        "--login"
        "--ime-user-dir"
        "/var/lib/kmscon/rime-${vtToken}"
      ]
      ++ optional (cfg.extraKmsconOptions != "") cfg.extraKmsconOptions
      ++ [
        "--"
        stageExe
        "--vt"
        vtToken
        "--config"
        "${stageRuntimeConfig}"
      ]
    );

  tty1GreeterScript = pkgs.writeShellScript "kmscon-stage-tty1" ''
    mkdir -p /var/lib/kmscon
    exec >/dev/null 2>&1
    exec ${mkKmsconCommand "tty1"}
  '';

  screenOpt = toString (kmsconCfg.config.screen or "");
  inferredOrientation =
    if hasInfix "right" screenOpt then
      "right"
    else if hasInfix "left" screenOpt then
      "left"
    else if hasInfix "inverted" screenOpt || hasInfix "upside" screenOpt then
      "upside-down"
    else
      "auto";

  bgrtCaptureCommand = escapeShellArgs [
    bgrtExe
    "--capture-early"
    "/run/bgrt-captured"
  ];

  bgrtBootCommand = escapeShellArgs (
    [
      bgrtExe
      "--duration-ms"
      (toString cfg.bgrtDissolve.durationMs)
      "--orientation"
      cfg.bgrtDissolve.orientation
      "--pid-file"
      "/run/bgrt-dissolve.pid"
      "--hold-until-signal"
      "--hold-timeout-ms"
      "8000"
    ]
    ++ optional cfg.oledBatteryBlack "--oled-battery-black"
  );

  bgrtShutdownCommand = escapeShellArgs (
    [
      bgrtExe
      "--shutdown"
      "--duration-ms"
      (toString cfg.bgrtDissolve.shutdownDurationMs)
      "--orientation"
      cfg.bgrtDissolve.orientation
    ]
    ++ optional cfg.oledBatteryBlack "--oled-battery-black"
  );

  extraVts = genList (i: "tty${toString (i + 2)}") (cfg.vtCount - 1);
in
{
  options.kyaru.desktop.kmsconStage = {
    enable = mkOption {
      type = types.bool;
      default = config.kyaru.desktop.enable && config.services.xserver.autorun;
      defaultText = literalExpression "config.kyaru.desktop.enable && config.services.xserver.autorun";
      description = ''
        Enable the unified kmscon + greetd boot & login stage across tty1..tty6.
        Automatically enabled on interactive desktop hosts (`sarendia`, `lucent`) and
        disabled on headless/non-autorun servers (`caon`, `forester`, `dragons-nest`).
      '';
    };

    user = mkOption {
      type = types.str;
      default = "kyaru";
      description = "Default interactive user pre-filled by kmscon-stage.";
    };

    vtCount = mkOption {
      type = types.ints.between 1 12;
      default = 6;
      description = "Total active kmscon VTs (`tty1..ttyN`) for cyclic `Alt+Left/Right` switching.";
    };

    oledBatteryBlack = mkOption {
      type = types.bool;
      default = config.networking.hostName == "lucent-academy";
      defaultText = literalExpression ''config.networking.hostName == "lucent-academy"'';
      description = ''
        Sink the stage background to pure `#000000` (zero OLED panel glow) when running on
        battery power, and restore the soft machine chord tint when plugged into AC power.
      '';
    };

    kmsconBasePackage = mkOption {
      type = types.package;
      default = pkgs.kyaru.kmscon-rime;
      defaultText = literalExpression "pkgs.kyaru.kmscon-rime";
      description = "Base kmscon-rime package before applying the `MAX_VT` wrap bound.";
    };

    stagePackage = mkOption {
      type = types.package;
      default = pkgs.kyaru.kmscon-stage;
      defaultText = literalExpression "pkgs.kyaru.kmscon-stage";
      description = "Package providing the `kmscon-stage` and `bgrt-dissolve` executables.";
    };

    bgrtDissolve = {
      enable = mkOption {
        type = types.bool;
        default = true;
        description = "Dissolve the UEFI BGRT firmware logo smoothly into the sleeping portrait before greetd starts.";
      };

      shutdownEnable = mkOption {
        type = types.bool;
        default = true;
        description = "Play the 650ms inward star-convergence animation to `#000000` on poweroff/reboot.";
      };

      package = mkOption {
        type = types.package;
        default = cfg.stagePackage;
        defaultText = literalExpression "config.kyaru.desktop.kmsconStage.stagePackage";
        description = "Package providing `bin/bgrt-dissolve`.";
      };

      durationMs = mkOption {
        type = types.ints.between 200 10000;
        default = 1150;
        description = "Duration of the 2-stage Bezier BGRT dissolve in milliseconds.";
      };

      shutdownDurationMs = mkOption {
        type = types.ints.between 200 5000;
        default = 650;
        description = "Duration of the shutdown inward star-convergence in milliseconds.";
      };

      orientation = mkOption {
        type = types.enum [
          "auto"
          "normal"
          "right"
          "left"
          "upside-down"
        ];
        default = inferredOrientation;
        defaultText = literalExpression "inferred from services.kmscon.config.screen";
        description = "Panel orientation passed to `bgrt-dissolve`.";
      };
    };

    guiSessions = mkOption {
      type = types.listOf (
        types.submodule {
          options = {
            key = mkOption { type = types.str; };
            label = mkOption { type = types.str; };
            desktopFile = mkOption { type = types.str; };
          };
        }
      );
      default = defaultGuiSessions;
      defaultText = literalExpression "defaultGuiSessions";
      description = "Ordered Wayland desktop sessions offered on tty1 before `nushell`.";
    };

    extraKmsconOptions = mkOption {
      type = types.separatedString " ";
      default = "";
      description = "Additional flags appended to kmscon before `--`.";
    };

    peersFile = mkOption {
      type = types.nullOr types.str;
      default = null;
      description = "Optional path to a multi-node continuity `peers.json` for sky companion stars.";
    };

    quietBoot = mkOption {
      type = types.bool;
      default = true;
      description = "Start `greetd` immediately (`Type=simple`) and hush kernel/systemd console logs on tty1.";
    };
  };

  config = mkIf cfg.enable (mkMerge [
    {
      kyaru.desktop.kmscon.enable = mkDefault true;
      services.kmscon.package = mkForce kmsconPackage;

      # Hand display-manager.service & tty1 exclusively to greetd
      services.displayManager.sddm.enable = mkForce false;
      services.displayManager.dux-greeter.enable = mkForce false;

      # ------------------------------------------------------------------------
      # 1. greetd on tty1 (`default_session` = root kmscon wrapping kmscon-stage)
      # ------------------------------------------------------------------------
      services.greetd = {
        enable = true;
        useTextGreeter = false;
        settings = {
          terminal = {
            vt = 1;
            switch = true;
          };
          default_session = {
            user = "root";
            service = "greetd-greeter";
            command = "${tty1GreeterScript}";
          };
        };
      };

      systemd.services.greetd = {
        after =
          optional config.kyaru.theme.enable "machine-theme.service"
          ++ optional cfg.bgrtDissolve.enable "bgrt-dissolve.service";
        wants =
          optional config.kyaru.theme.enable "machine-theme.service"
          ++ optional cfg.bgrtDissolve.enable "bgrt-dissolve.service";
        serviceConfig = {
          StateDirectory = "kmscon";
        };
      };

      # ------------------------------------------------------------------------
      # 2. PAM & KWallet Auto-Unlock Chain
      # ------------------------------------------------------------------------
      security.pam.services.greetd-greeter = {
        useDefaultRules = false;
        rules = {
          auth = utils.pam.autoOrderRules [
            {
              name = "permit";
              control = "required";
              modulePath = "${config.security.pam.package}/lib/security/pam_permit.so";
            }
          ];
          account = utils.pam.autoOrderRules [
            {
              name = "unix";
              control = "required";
              modulePath = config.security.pam.pam_unixModulePath;
            }
          ];
          session = utils.pam.autoOrderRules [
            {
              name = "env";
              control = "required";
              modulePath = "${config.security.pam.package}/lib/security/pam_env.so";
              settings = {
                conffile = "/etc/pam/environment";
                readenv = 0;
              };
            }
          ];
        };
      };

      security.pam.services.login = {
        kwallet = {
          enable = mkDefault true;
          package = mkDefault pkgs.kdePackages.kwallet-pam;
        };
        fprintAuth = false;
      }
      // lib.optionalAttrs (options.services ? howdy) {
        howdy.enable = false;
      };

      systemd.packages = [ pkgs.kdePackages.kwallet-pam ];

      # ------------------------------------------------------------------------
      # 3. tty1..tty6 Full Coverage & Eliminating Empty tty7..tty24
      # ------------------------------------------------------------------------
      services.logind.settings.Login = {
        NAutoVTs = cfg.vtCount;
        ReserveVT = cfg.vtCount;
        HandlePowerKey = mkDefault "suspend";
        HandlePowerKeyLongPress = mkDefault "poweroff";
      };

      # Hardware watchdogs like qcom_wdt (max_timeout = 32s) reject systemd's
      # 10min default with EINVAL and write an error directly to /dev/console.
      systemd.settings.Manager.RebootWatchdogSec = mkDefault "30s";

      systemd.services."kmsconvt@" = {
        after =
          [ "greetd.service" ]
          ++ optional cfg.bgrtDissolve.enable "bgrt-dissolve.service";
        serviceConfig.ExecStart = mkForce [
          ""
          (mkKmsconCommand "%I")
        ];
      };

      systemd.targets.getty.wants = map (vt: "kmsconvt@${vt}.service") extraVts;
    }

    # --------------------------------------------------------------------------
    # 4. Early Boot 2-Stage Bezier BGRT Dissolve (`bgrt-dissolve.service`)
    # --------------------------------------------------------------------------
    (mkIf cfg.bgrtDissolve.enable {
      systemd.services.bgrt-capture = {
        description = "Capture early simpledrm firmware splash before native KMS driver takeover";
        wantedBy = [ "sysinit.target" ];
        before = [
          "systemd-udev-trigger.service"
          "systemd-modules-load.service"
          "bgrt-dissolve.service"
        ];
        unitConfig = {
          DefaultDependencies = false;
          Conflicts = [ "shutdown.target" ];
          ConditionPathExists = [
            "!/sys/firmware/acpi/bgrt/image"
            "/dev/fb0"
          ];
        };
        serviceConfig = {
          Type = "oneshot";
          RemainAfterExit = true;
          ExecStart = bgrtCaptureCommand;
          SuccessExitStatus = "0 1";
        };
      };

      systemd.services.bgrt-dissolve = {
        description = "Dissolve UEFI BGRT firmware splash into kmscon-stage sleeping portrait";
        wantedBy = [ "graphical.target" ];
        after =
          [
            "bgrt-capture.service"
            "systemd-udev-trigger.service"
            "systemd-vconsole-setup.service"
          ]
          ++ optional config.kyaru.theme.enable "machine-theme.service";
        wants = optional config.kyaru.theme.enable "machine-theme.service";
        before = [
          "greetd.service"
          "display-manager.service"
        ];
        unitConfig = {
          DefaultDependencies = false;
          Conflicts = [ "shutdown.target" ];
          ConditionPathExists = "/dev/dri";
        };
        serviceConfig = {
          Type = "notify";
          NotifyAccess = "main";
          RemainAfterExit = true;
          ExecStart = bgrtBootCommand;
          Restart = "no";
        };
      };
    })

    # --------------------------------------------------------------------------
    # 5. Shutdown / Reboot Star-Convergence (`kmscon-shutdown.service`)
    # --------------------------------------------------------------------------
    (mkIf cfg.bgrtDissolve.shutdownEnable {
      systemd.services.kmscon-shutdown = {
        description = "Converge kmscon-stage starlight to #000000 before poweroff/reboot";
        wantedBy = [
          "poweroff.target"
          "reboot.target"
          "halt.target"
        ];
        after = [
          "display-manager.service"
          "greetd.service"
        ] ++ map (vt: "kmsconvt@${vt}.service") extraVts;
        before = [
          "systemd-poweroff.service"
          "systemd-reboot.service"
          "systemd-halt.service"
          "systemd-kexec.service"
        ];
        unitConfig = {
          DefaultDependencies = false;
          ConditionPathExists = "/dev/dri";
        };
        serviceConfig = {
          Type = "oneshot";
          ExecStart = bgrtShutdownCommand;
          TimeoutStartSec = "25s";
        };
      };
    })

    # --------------------------------------------------------------------------
    # 6. Smooth KDE Plasma 6 Handoff (Disable jarring black-gear KSplash)
    # --------------------------------------------------------------------------
    (mkIf config.services.desktopManager.plasma6.enable {
      environment.etc."xdg/ksplashrc".text = ''
        [KSplash]
        Engine=none
        Theme=None
      '';
    })

    # --------------------------------------------------------------------------
    # 7. Early Stage Startup (`Type=simple` instead of `Type=idle` + quiet console)
    # --------------------------------------------------------------------------
    (mkIf cfg.quietBoot {
      systemd.services.greetd.serviceConfig.Type = mkForce "simple";

      boot.consoleLogLevel = mkDefault 0;
      boot.kernelParams = [
        "quiet"
        "systemd.show_status=false"
        "rd.udev.log_level=3"
        "vt.global_cursor_default=0"
        "fbcon=map:9"
      ];
    })
  ]);
}
