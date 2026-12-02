{
  lib,
  rustPlatform,
  pkg-config,
  libdrm,
  pam,
  systemd,
}:

rustPlatform.buildRustPackage {
  pname = "kmscon-stage";
  version = "0.2.0";

  src = lib.fileset.toSource {
    root = ./.;
    fileset = lib.fileset.unions [
      ./Cargo.toml
      ./Cargo.lock
      ./build.rs
      ./src
    ];
  };

  cargoLock.lockFile = ./Cargo.lock;

  nativeBuildInputs = [ pkg-config ];
  buildInputs = [
    libdrm
    pam
    systemd
  ];

  doCheck = true;

  meta = {
    description = "Unified Rust kmscon boot river, reactive braille stage, greetd/PAM login, and DRM BGRT Bezier dissolve";
    license = lib.licenses.mit;
    platforms = lib.platforms.linux;
    mainProgram = "kmscon-stage";
  };
}
