{
  lib,
  stdenv,
  pkg-config,
  libdrm,
}:

stdenv.mkDerivation {
  pname = "bgrt-dissolve";
  version = "0.1.0";

  src = lib.fileset.toSource {
    root = ./.;
    fileset = lib.fileset.unions [
      ./Makefile
      ./bgrt-dissolve.c
    ];
  };

  nativeBuildInputs = [ pkg-config ];
  buildInputs = [ libdrm ];

  installFlags = [ "PREFIX=$(out)" ];

  meta = {
    description = "Lightweight DRM KMS transition from ACPI BGRT firmware logo to kmscon stage";
    license = lib.licenses.mit;
    platforms = lib.platforms.linux;
    mainProgram = "bgrt-dissolve";
  };
}
