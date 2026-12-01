{ self, inputs, ... }:
{
  perSystem = { system, pkgs, ... }: {
    _module.args.pkgs = import inputs.nixpkgs {
      inherit system;
      overlays = self.lib.packages.defaultOverlays;
      config = import ../nixpkgs-config.nix;
    };
    packages = pkgs.kyaru;
  };
}
