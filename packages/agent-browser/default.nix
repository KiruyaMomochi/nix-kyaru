{
  lib,
  stdenv,
  fetchFromGitHub,
  fetchPnpmDeps,
  rustPlatform,
  nodejs,
  pnpm_11,
  pnpmConfigHook,
  coreutils,
  darwin,
  geist-font,
  nix-update-script,
  which,
  writableTmpDirAsHomeHook,
}:
let
  pnpm = pnpm_11;
in
# Bump ahead of nixpkgs-unstable (0.41.1) for Firefox WebDriver BiDi & attach support (v0.45.0+).
rustPlatform.buildRustPackage (finalAttrs: {
  pname = "agent-browser";
  version = "0.45.0";

  src = fetchFromGitHub {
    owner = "vercel-labs";
    repo = "agent-browser";
    tag = "v${finalAttrs.version}";
    hash = "sha256-KS1GdQJS08DVbnzSGN2py28Sgey6E7ohkBPZU4q6rho=";
  };

  sourceRoot = "${finalAttrs.src.name}/cli";

  cargoHash = "sha256-suI/aRLanHNLoDip5bm5DHY/PZT9UcRo6LswmmVSJhA=";

  postUnpack = ''
    chmod u+w source/packages/dashboard
    cp -r ${finalAttrs.passthru.dashboard} source/packages/dashboard/out
  '';

  postPatch = ''
    substituteInPlace src/doctor/helpers.rs src/install.rs \
      src/native/cdp/chrome.rs src/native/cdp/lightpanda.rs \
      src/native/cdp/obscura.rs src/native/webdriver/driver.rs \
      --replace-fail '"which"' '"${lib.getExe which}"'

    substituteInPlace src/native/browser.rs src/native/cdp/obscura.rs \
      --replace-fail '"/bin/sleep"' '"${lib.getExe' coreutils "sleep"}"'
    substituteInPlace src/native/e2e_tests.rs \
      --replace-fail '"/bin/false"' '"${lib.getExe' coreutils "false"}"'
  '';

  nativeCheckInputs = [
    writableTmpDirAsHomeHook
  ]
  ++ lib.optionals stdenv.hostPlatform.isDarwin [ darwin.DarwinTools ];

  dontUseCargoParallelTests = true;

  checkFlags = [
    # Replay calls ensure_browser() before rejecting the evaluate step, which
    # succeeds on GitHub Actions runners with preinstalled Chrome but fails in
    # the Nix build sandbox with "Chrome not found".
    "--skip=native::actions::tests::a_rejected_write_with_stripped_credentials_still_reaches_the_replay"
  ] ++ lib.optionals (stdenv.hostPlatform.isLinux && stdenv.hostPlatform.isAarch64) [
    "--skip=install_rejects_an_invalid_explicit_ca_before_network_or_daemon"
  ];

  __darwinAllowLocalNetworking = true;

  postInstall = ''
    cp -r ../skills $out/skills
    cp -r ../skill-data $out/skill-data
  '';

  passthru = {
    dashboard = stdenv.mkDerivation (finalAttrs': {
      pname = "agent-browser-dashboard";
      inherit (finalAttrs) version src;

      nativeBuildInputs = [
        nodejs
        pnpm
        pnpmConfigHook
      ];

      __darwinAllowLocalNetworking = true;

      pnpmDeps = fetchPnpmDeps {
        pname = "agent-browser-dashboard";
        inherit (finalAttrs') version src;
        inherit pnpm;
        pnpmWorkspaces = [ "dashboard" ];
        fetcherVersion = 4;
        hash = "sha256-gSxTBHR2Fcaq/hUSiOMK5W+6+fLw/D2sCRurXEP8ApI=";
      };

      pnpmWorkspaces = [ "dashboard" ];

      postPatch = ''
        substituteInPlace packages/dashboard/src/app/layout.tsx --replace-fail \
          '{ Geist } from "next/font/google"' \
          'localFont from "next/font/local"'

        substituteInPlace packages/dashboard/src/app/layout.tsx --replace-fail \
          'Geist({ subsets: ["latin"], variable: "--font-sans" })' \
          'localFont({ src: "./Geist-Regular.otf", variable: "--font-sans" })'

        cp "${geist-font}/share/fonts/opentype/Geist-Regular.otf" \
          packages/dashboard/src/app/Geist-Regular.otf
      '';

      buildPhase = ''
        runHook preBuild
        pnpm --filter dashboard build
        runHook postBuild
      '';

      installPhase = ''
        runHook preInstall
        cp -r packages/dashboard/out $out
        runHook postInstall
      '';
    });
    updateScript = nix-update-script {
      extraArgs = [
        "--subpackage"
        "dashboard"
      ];
    };
  };

  meta = {
    description = "Headless browser automation CLI for AI agents";
    homepage = "https://github.com/vercel-labs/agent-browser";
    license = lib.licenses.asl20;
    sourceProvenance = with lib.sourceTypes; [ fromSource ];
    platforms = lib.platforms.linux ++ lib.platforms.darwin;
    maintainers = with lib.maintainers; [
      baptiste0928
      codgician
    ];
    mainProgram = "agent-browser";
  };
})
