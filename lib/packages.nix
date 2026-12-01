{ inputs, lib, self, ... }:
{
  defaultOverlays = [ inputs.self.overlays.default ];

  mkPkgs = pkgs: system: import pkgs {
    inherit system;
    config = import ../nixpkgs-config.nix;
  };

  mkPkgsWithConfig = pkgs: system: extraConfig: import pkgs {
    inherit system;
    overlays = self.defaultOverlays;
    config = (import ../nixpkgs-config.nix) // extraConfig;
  };

  mkPkgsNoCuda = pkgs: system: self.mkPkgsWithConfig pkgs system {
    cudaSupport = false;
  };

  # Memoized per-system non-CUDA package set so homeConfigurations and overlays
  # don't re-instantiate nixpkgs from scratch for every host/user pair.
  pkgsNoCuda = lib.genAttrs (import inputs.systems) (
    system: self.mkPkgsNoCuda inputs.nixpkgs system
  );

  mkPackages = pkgs:
    let
      scope = lib.makeScope pkgs.newScope (_: { inherit inputs; });
      dirScope = lib.filesystem.packagesFromDirectoryRecursive {
        inherit (scope) callPackage newScope;
        directory = ../packages;
      };
    in
    dirScope.packages dirScope;
}
