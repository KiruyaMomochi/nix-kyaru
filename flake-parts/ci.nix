{ self, inputs, ... }:
let
  inherit (inputs.nixpkgs) lib;

  runnerFor = system:
    if system == "aarch64-linux" then "ubuntu-24.04-arm" else "ubuntu-latest";

  freeDiskFor = system: system == "x86_64-linux";

  mkEntry = { name, attr, system }: {
    inherit name attr;
    runner = runnerFor system;
    free_disk = freeDiskFor system;
  };

  # Hosts omitted from public CI (retired / special-purpose).
  excludeHosts = [
    "elizabeth"
    "labyrinth"
    "lucent-wsl"
    "twilight-caravan"
  ];

  # `kyaru` is an alias for `kyaru-headless`; skip the duplicate.
  excludeHomes = [
    "kyaru-headless"
  ];

  # Hosts whose top-level build should wait for `kernels` to populate Attic first.
  kernelDependentHosts = [
    "lucent-academy"
  ];

  # Standalone packages to build and cache explicitly in CI.
  ciPackages = [
    { name = "caddy-naive"; system = "x86_64-linux"; }
    { name = "vlmcsd"; system = "x86_64-linux"; }
    { name = "hermes-agent"; system = "x86_64-linux"; }
  ];

  kernelEntries = [
    {
      name = "kernel:lucent-base";
      attr = "nixosConfigurations.lucent-academy.config.boot.kernelPackages.kernel";
      system = "aarch64-linux";
    }
    {
      name = "kernel:lucent-cxsd";
      attr = "nixosConfigurations.lucent-academy.config.specialisation.cxsd.configuration.boot.kernelPackages.kernel";
      system = "aarch64-linux";
    }
    {
      name = "kernel:lucent-el2-cxsd";
      attr = "nixosConfigurations.lucent-academy.config.specialisation.el2-cxsd.configuration.boot.kernelPackages.kernel";
      system = "aarch64-linux";
    }
  ];

  hostEntries = filterFn:
    lib.pipe self.nixosConfigurations [
      (lib.filterAttrs (name: _: !(builtins.elem name excludeHosts) && filterFn name))
      (lib.mapAttrsToList (name: cfg: mkEntry {
        name = "host:${name}";
        attr = ''nixosConfigurations."${name}".config.system.build.toplevel'';
        system = cfg.pkgs.stdenv.hostPlatform.system;
      }))
    ];

  homeEntries =
    lib.pipe self.homeConfigurations [
      (lib.filterAttrs (name: _: !(builtins.elem name excludeHomes)))
      (lib.mapAttrsToList (name: cfg: mkEntry {
        name = "home:${name}";
        attr = ''homeConfigurations."${name}".activationPackage'';
        system = cfg.pkgs.stdenv.hostPlatform.system;
      }))
    ];

  packageEntries = map ({ name, system }: mkEntry {
    name = "pkg:${name}";
    attr = ''packages."${system}"."${name}"'';
    inherit system;
  }) ciPackages;
in
{
  flake.ciMatrix = {
    packages = {
      include = packageEntries;
    };
    kernels = {
      include = map mkEntry kernelEntries;
    };
    main = {
      include =
        hostEntries (name: !(builtins.elem name kernelDependentHosts))
        ++ homeEntries;
    };
    afterKernels = {
      include = hostEntries (name: builtins.elem name kernelDependentHosts);
    };
  };
}
