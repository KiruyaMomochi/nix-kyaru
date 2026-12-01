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
    filterAttrs
    genList
    getExe
    hasInfix
    literalExpression
    mkDefault
    mkEnableOption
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
    builtins.toJSON {
      inherit (config.networking) hostName;
      inherit (cfg) user vtCount oledBatteryBlack;
      libpamPath = "${config.security.pam.package}/lib/libpam.so.0";
      nushellPath = "${pkgs.nushell}/bin/nu";
      sessions = cfg.guiSessions;
    }
  );

  stageExe = getExe cfg.stagePackage;

  mkKmsconCommand =
    vtToken:
    concatStringsSep " " (
      [
        (getExe kmsconPackage)
        "--configdir"
        (if config.kyaru.theme.enable then "/run/machine-theme/kmscon/${vtToken}" else "${baseConfigDir}")
        "--vt=${vtToken}"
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

  # Zero-flicker UEFI BGRT -> kmscon-stage handoff script:
  # Reads live tty1 palette from `/run/machine-theme/current.json` (or `#000000` when
  # running unplugged with `oledBatteryBlack`), plays `bgrt-dissolve --hold-until-signal`
  # for `durationMs`, then notifies systemd once `drmDropMaster` has completed so `greetd`
  # takes over DRM Master with the pure stage background still held on the CRTC!
  bgrtDissolveScript = pkgs.writeShellScript "bgrt-dissolve-handoff" ''
    set -euo pipefail
    eval "$(${pkgs.python3}/bin/python3 - <<'PY'
import json
from pathlib import Path

bg, cl, cm, cr = "23,16,24", "205,156,245", "234,155,224", "243,139,181"
cur = Path("/run/machine-theme/current.json")
if cur.is_file():
    try:
        r1 = json.loads(cur.read_text()).get("rooms", {}).get("tty1", {})
        fmt = lambda k, d: ",".join(map(str, r1[k])) if k in r1 else d
        bg, cl, cm, cr = fmt("bg", bg), fmt("c_left", cl), fmt("c_mid", cm), fmt("c_right", cr)
    except Exception:
        pass

oled_black = ${if cfg.oledBatteryBlack then "True" else "False"}
if oled_black:
    ps = Path("/sys/class/power_supply")
    if ps.is_dir():
        discharging = False
        mains = []
        has_bat = False
        for e in ps.iterdir():
            t = (e / "type").read_text().strip() if (e / "type").is_file() else ""
            if t == "Battery":
                has_bat = True
                if (e / "status").is_file() and (e / "status").read_text().strip() == "Discharging":
                    discharging = True
            elif t in ("Mains", "USB") and (e / "online").is_file():
                v = (e / "online").read_text().strip()
                if v in ("0", "1"):
                    mains.append(int(v))
        if has_bat and (discharging or (mains and all(v == 0 for v in mains))):
            bg = "0,0,0"

print(f"BG='{bg}' CLEFT='{cl}' CMID='{cm}' CRIGHT='{cr}'")
PY
    )"

    ${getExe cfg.bgrtDissolve.package} \
      --duration-ms ${toString cfg.bgrtDissolve.durationMs} \
      --orientation ${cfg.bgrtDissolve.orientation} \
      --bg "$BG" \
      --c-left "$CLEFT" \
      --c-mid "$CMID" \
      --c-right "$CRIGHT" \
      --hold-until-signal &
    pid=$!
    echo "$pid" > /run/bgrt-dissolve.pid

    # Wait until dissolve finishes and drops DRM Master (`durationMs` + 60ms settle),
    # then signal READY so `greetd.service` starts `kmscon` seamlessly on top!
    sleep_sec="$(${pkgs.python3}/bin/python3 -c "print(f'{(${toString cfg.bgrtDissolve.durationMs} + 60) / 1000.0:.3f}')")"
    sleep "$sleep_sec"
    ${config.systemd.package}/bin/systemd-notify --ready || true

    # Safety timeout (8s) in case kmscon-stage doesn't send SIGTERM earlier
    ( sleep 8; kill -TERM "$pid" 2>/dev/null || true ) &
    wait "$pid" || true
    rm -f /run/bgrt-dissolve.pid
  '';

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
      description = "Package providing the `kmscon-stage` executable.";
    };

    bgrtDissolve = {
      enable = mkOption {
        type = types.bool;
        default = true;
        description = "Dissolve the UEFI BGRT firmware logo smoothly into the tty1 stage background before greetd starts.";
      };

      package = mkOption {
        type = types.package;
        default = pkgs.kyaru.bgrt-dissolve;
        defaultText = literalExpression "pkgs.kyaru.bgrt-dissolve";
        description = "Package providing `bgrt-dissolve`.";
      };

      durationMs = mkOption {
        type = types.ints.between 200 10000;
        default = 1150;
        description = "Duration of the BGRT star-ring dissolve in milliseconds.";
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
      };

      systemd.services."kmsconvt@".serviceConfig.ExecStart = mkForce [
        ""
        (mkKmsconCommand "%I")
      ];

      systemd.targets.getty.wants = map (vt: "kmsconvt@${vt}.service") extraVts;
    }

    # --------------------------------------------------------------------------
    # 4. Early Boot UEFI BGRT Star-Ring Dissolve (`bgrt-dissolve.service`)
    # --------------------------------------------------------------------------
    (mkIf cfg.bgrtDissolve.enable {
      systemd.services.bgrt-dissolve = {
        description = "Dissolve UEFI BGRT firmware splash into kmscon-stage background";
        wantedBy = [ "graphical.target" ];
        after =
          [ "systemd-udev-trigger.service" "systemd-vconsole-setup.service" ]
          ++ optional config.kyaru.theme.enable "machine-theme.service";
        wants = optional config.kyaru.theme.enable "machine-theme.service";
        before = [ "greetd.service" "display-manager.service" ];
        unitConfig = {
          DefaultDependencies = false;
          Conflicts = [ "shutdown.target" ];
          ConditionPathExists = "/dev/dri";
        };
        serviceConfig = {
          Type = "notify";
          NotifyAccess = "all";
          RemainAfterExit = true;
          ExecStart = "${bgrtDissolveScript}";
          Restart = "no";
        };
      };
    })

    # --------------------------------------------------------------------------
    # 5. Smooth KDE Plasma 6 Handoff (Disable jarring black-gear KSplash)
    # --------------------------------------------------------------------------
    (mkIf config.services.desktopManager.plasma6.enable {
      environment.etc."xdg/ksplashrc".text = ''
        [KSplash]
        Engine=none
        Theme=None
      '';
    })

    # --------------------------------------------------------------------------
    # 6. Early Stage Startup (`Type=simple` instead of `Type=idle` + quiet console)
    # --------------------------------------------------------------------------
    (mkIf cfg.quietBoot {
      systemd.services.greetd.serviceConfig.Type = mkForce "simple";

      boot.kernelParams = [
        "quiet"
        "loglevel=3"
        "systemd.show_status=false"
        "rd.udev.log_level=3"
        "vt.global_cursor_default=0"
      ];
    })
  ]);
}
