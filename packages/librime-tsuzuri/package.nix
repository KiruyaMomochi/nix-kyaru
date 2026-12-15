{
  lib,
  stdenvNoCC,
}:
stdenvNoCC.mkDerivation {
  pname = "librime-tsuzuri";
  version = "0.1.0";
  src = lib.cleanSource ./.;

  installPhase = ''
    runHook preInstall
    mkdir -p $out
    cp -r src $out/
    install -m 644 CMakeLists.txt $out/
    runHook postInstall
  '';

  meta = {
    description = "librime candidate queue filter and schema keystroke encoder plugin";
    license = lib.licenses.bsd3;
    platforms = lib.platforms.unix;
  };
}
