{
  lib,
  stdenv,
  fetchzip,
  writeShellApplication,
  gh,
  jq,
  nix,
  coreutils,
  autoPatchelfHook,
  patchelfUnstable, # required for --no-clobber-old-sections (Firefox relrhack)
  wrapGAppsHook3,
  alsa-lib,
  adwaita-icon-theme,
  dbus-glib,
  gtk3,
  libGL,
  libva,
  libxtst,
  curl,
  pciutils,
  pipewire,
  camoufoxBinSource ? lib.importJSON ./versions.json,
}:
let
  inherit (camoufoxBinSource) release sources;
  homepage = "https://github.com/daijro/camoufox";

  displayVersion = lib.removePrefix "v" release;
  firefoxVersion = builtins.head (lib.splitString "-" displayVersion);
  camoufoxRelease = lib.removePrefix "${firefoxVersion}-" displayVersion;

  archTokens = {
    x86_64-linux = "x86_64";
    aarch64-linux = "arm64";
  };
  system = stdenv.hostPlatform.system;
  isSupported = (archTokens ? ${system}) && (sources ? ${system});
  source =
    if isSupported then
      sources.${system}
    else
      {
        version = "0";
        hash = lib.fakeHash;
      };
  asset = "camoucat-${source.version}-lin.${archTokens.${system} or "unknown"}.zip";

  libDir = "lib/camoufox-bin-${displayVersion}";
in
stdenv.mkDerivation {
  pname = "camoufox-bin";
  version = displayVersion;

  src = fetchzip {
    url = "${homepage}/releases/download/${release}/${asset}";
    inherit (source) hash;
    stripRoot = false;
  };

  nativeBuildInputs = [
    autoPatchelfHook
    patchelfUnstable
    wrapGAppsHook3
  ];

  buildInputs = [
    gtk3
    adwaita-icon-theme
    alsa-lib
    dbus-glib
    libxtst
  ];

  # dlopen()ed at runtime rather than linked, so autoPatchelf cannot discover them.
  runtimeDependencies = [
    curl
    pciutils
    libGL
    libva.out
  ];
  appendRunpaths = [ "${pipewire}/lib" ];

  # Firefox post-processes its own relocations from a fixed offset ("relrhack"),
  # so the patched binaries must keep their original section layout.
  patchelfFlags = [ "--no-clobber-old-sections" ];

  dontConfigure = true;
  dontBuild = true;

  preFixup = ''
    gappsWrapperArgs+=(
      --set-default FONTCONFIG_FILE "$out/${libDir}/fonts.conf"
    )
  '';

  installPhase = ''
    runHook preInstall

    mkdir -p "$out/${libDir}"
    cp -r * "$out/${libDir}/"

    # Rewrite relative <dir prefix="cwd">fonts</dir> so standalone launches
    # resolve Camoufox's bundled fonts regardless of working directory.
    cp "$out/${libDir}/fontconfig/linux/fonts.conf" "$out/${libDir}/fonts.conf"
    substituteInPlace "$out/${libDir}/fonts.conf" \
      --replace-fail '<dir prefix="cwd">fonts</dir>' \
        "<dir>$out/${libDir}/fonts</dir>"

    mkdir -p "$out/bin"
    exe="camoucat"
    if [ ! -e "$out/${libDir}/$exe" ]; then
      exe="camoufox"
    fi
    ln -s "$out/${libDir}/$exe" "$out/bin/camoufox"
    if [ "$exe" != "camoufox" ]; then
      ln -s "$out/${libDir}/$exe" "$out/bin/$exe"
    fi

    for asset in application.ini addons fontconfig fonts; do
      ln -s "$out/${libDir}/$asset" "$out/bin/$asset"
    done
    cp -f "$out/${libDir}/properties.json" "$out/bin/properties.json"
    printf '{"version":"%s","release":"%s"}\n' \
      '${firefoxVersion}' '${camoufoxRelease}' > "$out/bin/version.json"

    runHook postInstall
  '';

  passthru = {
    inherit
      displayVersion
      firefoxVersion
      release
      ;
    updateScript = writeShellApplication {
      name = "camoufox-bin-update";
      runtimeInputs = [
        gh
        jq
        nix
        coreutils
      ];
      text = builtins.readFile ./update.sh;
    };
  };

  meta = {
    description = "Camoufox browser from a prebuilt upstream release, patched to run on NixOS";
    inherit homepage;
    license = lib.licenses.mpl20;
    sourceProvenance = with lib.sourceTypes; [ binaryNativeCode ];
    platforms = [
      "x86_64-linux"
      "aarch64-linux"
    ];
    mainProgram = "camoufox";
  };
}
