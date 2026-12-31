{ inputs, lib, ... }:
let
  inherit (lib.modules) mkDefault;
in
{
  mkHost = system: hostname: config:
    lib.nixosSystem {
      inherit system;
      specialArgs = { inherit inputs; };
      modules = [
        {
          # Make `nix run nixpkgs#...` use the same nixpkgs as this flake.
          nix.registry.nixpkgs.flake = mkDefault inputs.nixpkgs;
          nixpkgs.config = import ../nixpkgs-config.nix;
          nixpkgs.overlays = inputs.self.lib.packages.defaultOverlays;
          networking.hostName = mkDefault hostname;
        }
        config
      ] ++ (lib.attrValues inputs.self.nixosModules);
    };

  # Common logic for loading hosts from nixosConfigurations directory
  loadHosts = src:
    (import ../load-tree.nix { inherit lib; }) {
      inherit src;
      defaultOnly = true;
      transform = cursor: module:
        if cursor == [ ] then module
        else if builtins.length cursor == 1 then module.default or null
        else null;
    };

  systemOverride = hostname: {
    "lucent-academy" = "aarch64-linux";
    "lucent-wsl" = "aarch64-linux";
  }.${hostname} or "x86_64-linux";
}
