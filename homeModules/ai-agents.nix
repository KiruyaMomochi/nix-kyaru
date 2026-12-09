{
  config,
  lib,
  pkgs,
  ...
}:
let
  cfg = config.programs.kyaru.aiAgents;

  mkWrapperOption = name: script: {
    enable = lib.mkOption {
      type = lib.types.bool;
      default = cfg.enable;
      defaultText = lib.literalExpression "config.programs.kyaru.aiAgents.enable";
      description = "Whether to install the ${name} wrapper.";
    };
    package = lib.mkOption {
      type = lib.types.package;
      default = pkgs.writeShellScriptBin name (builtins.readFile script);
      defaultText = lib.literalExpression ''pkgs.writeShellScriptBin "${name}" (builtins.readFile ../scripts/${name}-wrapper.sh)'';
      description = "The ${name} wrapper package.";
    };
  };
in
{
  options.programs.kyaru.aiAgents = {
    enable = lib.mkOption {
      type = lib.types.bool;
      default = true;
      description = "Whether to install AI coding agent wrappers by default.";
    };

    opencode = mkWrapperOption "opencode" ../scripts/opencode-wrapper.sh;
    claude = mkWrapperOption "claude" ../scripts/claude-wrapper.sh;
    pi = mkWrapperOption "pi" ../scripts/pi-wrapper.sh;
    agy = mkWrapperOption "agy" ../scripts/agy-wrapper.sh;
  };

  config = {
    home.packages =
      lib.optional cfg.opencode.enable cfg.opencode.package
      ++ lib.optional cfg.claude.enable cfg.claude.package
      ++ lib.optional cfg.pi.enable cfg.pi.package
      ++ lib.optional cfg.agy.enable cfg.agy.package;

    home.sessionVariables = lib.mkMerge [
      (lib.mkIf cfg.opencode.enable {
        # https://github.com/anomalyco/opencode/blob/dev/packages/opencode/src/flag/flag.ts
        OPENCODE_ENABLE_EXPERIMENTAL_MODELS = "1";
        OPENCODE_EXPERIMENTAL = "1";
        OPENCODE_ENABLE_EXA = "1";
      })
      (lib.mkIf cfg.pi.enable {
        PI_CACHE_RETENTION = "long";
      })
    ];
  };
}
