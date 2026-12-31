{ self, inputs, ... }:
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
        slirp4netns = prev.slirp4netns.overrideAttrs (oldAttrs: {
          patches = (oldAttrs.patches or [ ]) ++ [
            ./patches/slirp4netns.patch
          ];
        });
        # d2 0.12.0 refactored d2renderers/d2ascii into internal/ packages with
        # native rivo/uniseg Caption.DisplayWidth support, superseding d2-ascii-cjk-scale.patch.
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
        agent-browser = prev.agent-browser.overrideAttrs (finalAttrs: old: {
          version = "0.45.1";
          src = prev.fetchFromGitHub {
            owner = "vercel-labs";
            repo = "agent-browser";
            tag = "v${finalAttrs.version}";
            hash = "sha256-sPJfYU7CjBs7uht/Ss2wLUjhLUXYbyR5STBf1lSZ0K4=";
          };
          cargoDeps = prev.rustPlatform.fetchCargoVendor {
            inherit (finalAttrs) pname version src sourceRoot;
            hash = "sha256-WxUq129z7qaVqETCmXxr/ZJbBCwhNDJ/6/o8V17QFyg=";
          };
          postPatch = ''
            substituteInPlace src/doctor/helpers.rs src/install.rs \
              src/native/cdp/chrome.rs src/native/cdp/lightpanda.rs \
              src/native/cdp/obscura.rs src/native/webdriver/driver.rs \
              --replace-fail '"which"' '"${prev.lib.getExe final.which}"'

            substituteInPlace src/admission.rs src/native/browser.rs \
              --replace-fail '"/bin/sleep"' '"${prev.lib.getExe' final.coreutils "sleep"}"'
            substituteInPlace src/native/e2e_tests.rs \
              --replace-fail '"/bin/false"' '"${prev.lib.getExe' final.coreutils "false"}"'
          '';
          checkFlags = (old.checkFlags or [ ]) ++ [
            "--skip=native::actions::tests::locator_metadata_is_denied_when_get_is_denied_and_refused_on_non_locator_actions"
          ] ++ prev.lib.optionals (prev.stdenv.hostPlatform.isLinux && prev.stdenv.hostPlatform.isAarch64) [
            "--skip=install_rejects_an_invalid_explicit_ca_before_network_or_daemon"
          ];
        });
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
