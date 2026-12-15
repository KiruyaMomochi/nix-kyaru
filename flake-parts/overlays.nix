{ self, inputs, ... }:
# TODO: support patching package with only .patch files?
let
  inherit (self.lib.packages) mkPackages;
in
{
  flake = rec {
    overlay = overlays.default;
    overlays.default = (
      final: prev:
      let
        fenixOverlay = inputs.fenix.overlays.default;
        fenixApplied = fenixOverlay final prev;
      in
      {
        inherit (fenixApplied) fenix;
        kyaru = mkPackages final;
        # nix = prev.nix.overrideAttrs (old: {
        #   buildInputs = (old.buildInputs or [ ]) ++ [ final.aws-sdk-cpp ];
        # });
        slirp4netns = prev.slirp4netns.overrideAttrs (oldAttrs: {
          patches = (oldAttrs.patches or [ ]) ++ [
            ./patches/slirp4netns.patch
          ];
        });
        singularity = prev.singularity.override ({
          nvidia-docker = final.libnvidia-container;
        });
        d2 = prev.d2.overrideAttrs (old: {
          patches = (old.patches or [ ]) ++ [
            ./patches/d2-ascii-cjk-scale.patch
          ];
        });
        nushell = prev.nushell.overrideAttrs (old: {
          # reedline's Up/Down navigation defaults to PrefixSearch; switch to
          # SubstringSearch for fish-style mid-command history matching.
          postPatch = (old.postPatch or "") + ''
            reedline_dir=$(echo "$cargoDepsCopy"/*/reedline-*)
            substituteInPlace "$reedline_dir/src/engine.rs" \
              --replace-fail 'HistoryNavigationQuery::PrefixSearch(buffer)' \
                             'HistoryNavigationQuery::SubstringSearch(buffer)'
            sed -i 's/"files":{[^}]*}/"files":{}/' "$reedline_dir/.cargo-checksum.json"
          '';
        });
        # external-libs.patch drops upstream's `autoreconf -fi` on bundled RE-flex,
        # whose shipped aclocal.m4 targets automake 1.18 while nixpkgs ships 1.19.
        # xxhash 0.8.4 moved its CMakeLists from cmake_unofficial/ to build/cmake/.
        dragonflydb = prev.dragonflydb.overrideAttrs (old: {
          postPatch = (old.postPatch or "") + ''
            substituteInPlace helio/cmake/third_party.cmake \
              --replace-fail 'SOURCE_SUBDIR cmake_unofficial' 'SOURCE_SUBDIR build/cmake'
          '';
          preConfigure = old.preConfigure + "\n(cd build/deps-nixpkgs/reflex && autoreconf -fi)\n";
        });
        # krdp: nixpkgs missing plasma-wayland-protocols → WITH_PLASMA_SESSION not built
        # --plasma flag is a no-op without this, falls back to broken PortalSession
        # upstream CMakeLists: find_package(PlasmaWaylandProtocols REQUIRED) when BUILD_PLASMA_SESSION=ON
        kdePackages = prev.kdePackages.overrideScope (
          kfinal: kprev: {
            krdp = kprev.krdp.overrideAttrs (old: {
              buildInputs = (old.buildInputs or [ ]) ++ [
                kfinal.plasma-wayland-protocols
              ];
            });
            # KWin fires TextInputV3Interface::enableRequested() on every commit
            # while enabled instead of only when the client sent another enable,
            # making dismissed virtual keyboards pop back up on resize or scroll.
            kwin = kprev.kwin.overrideAttrs (old: {
              patches = (old.patches or [ ]) ++ [
                ./patches/kwin-textinput-v3-reenable.patch
              ];
            });
          }
        );
        # nixpkgs-unstable still ships 0.41.1; bump to 0.45.0+ for Firefox WebDriver BiDi & attach.
        agent-browser = final.kyaru.agent-browser;
        gemini-api-cli = final.kyaru.gemini-api-cli;
        openai-cli = final.kyaru.openai-cli;
        librime = prev.librime.override {
          plugins = [
            final.librime-lua
            final.librime-octagram
            final.kyaru.librime-tsuzuri
          ];
        };
      } // prev.lib.optionalAttrs prev.stdenv.hostPlatform.isAarch64 {
        # Hydra on nixpkgs-unstable frequently lags aarch64 source builds of Electron;
        # use upstream's prebuilt arm64 release so desktop apps never compile Chromium locally.
        electron = prev.electron-bin;
      }
    );
  };
}
