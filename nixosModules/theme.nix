{ config, lib, pkgs, ... }:
let
  cfg = config.kyaru.theme;
  kmsconTemplate = pkgs.writeText "machine-theme-kmscon.conf" (
    lib.generators.toKeyValue {
      mkKeyValue = k: v:
        if lib.isBool v then (lib.optionalString (!v) "no-") + k
        else "${k}=${toString v}";
    } (lib.filterAttrs (_: v: v != null) config.services.kmscon.config)
  );
in
{
  options.kyaru.theme = {
    enable = lib.mkOption {
      type = lib.types.bool;
      default = config.kyaru.desktop.kmscon.enable;
      description = "Generate the live machine palette and per-VT kmscon configuration.";
    };
    primary = lib.mkOption {
      type = lib.types.str;
      default = "#EA8AAE";
      description = "Machine primary seed in #RRGGBB form.";
    };
    accent = lib.mkOption {
      type = lib.types.str;
      default = "#8AB8F0";
      description = "Machine accent seed in #RRGGBB form.";
    };
    kmsconPadding = lib.mkOption {
      type = lib.types.ints.unsigned;
      default = 4;
      description = "Terminal padding in pixels.";
    };
    kmsconExtraGenerator = lib.mkOption {
      type = lib.types.nullOr lib.types.str;
      default = null;
      description = "Optional executable invoked as `<cmd> <current.json> <kmscon-out-dir>` to generate per-VT issue/asciicast assets.";
    };
  };

  config = lib.mkIf cfg.enable {
    assertions = [{
      assertion = builtins.all (color: builtins.match "#[0-9a-fA-F]{6}" color != null) [ cfg.primary cfg.accent ];
      message = "kyaru.theme.primary and kyaru.theme.accent must be #RRGGBB colours.";
    }];
    environment.etc."machine-theme.json".text = builtins.toJSON {
      inherit (config.networking) hostName;
      inherit (cfg) primary accent kmsconPadding kmsconExtraGenerator;
      kmsconTemplate = "${kmsconTemplate}";
    };
    environment.systemPackages = [ pkgs.kyaru.machine-theme ];
    systemd.services.machine-theme = {
      description = "Generate live machine theme";
      wantedBy = [
        "sysinit.target"
        "multi-user.target"
      ];
      conflicts = [ "shutdown.target" ];
      after = [ "systemd-tmpfiles-setup-dev.service" ];
      before = [
        "sysinit.target"
        "getty.target"
        "shutdown.target"
      ];
      unitConfig.DefaultDependencies = false;
      serviceConfig = {
        Type = "oneshot";
        RemainAfterExit = true;
        ExecStart = "${pkgs.kyaru.machine-theme}/bin/machine-theme-apply --no-reload";
        RuntimeDirectory = "machine-theme";
        RuntimeDirectoryMode = "0755";
        RuntimeDirectoryPreserve = "yes";
        UMask = "0022";
      };
    };
  };
}
