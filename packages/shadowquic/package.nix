{ lib
, rustPlatform
, fetchFromGitHub
, rust-jemalloc-sys
}:

rustPlatform.buildRustPackage (finalAttrs: {
  pname = "shadowquic";
  version = "0.5.2";

  src = fetchFromGitHub {
    owner = "spongebob888";
    repo = "shadowquic";
    tag = "v${finalAttrs.version}";
    hash = "sha256-C5slzsKzL3yIRrl6z0M1vtdLBaBvnUeDrY0YBVSnYps=";
  };

  cargoHash = "sha256-p8GKdFuAlN88GNAi9+i0FD7lDM5xXNkDvGzMTqm4C6A=";

  buildInputs = [ rust-jemalloc-sys ];

  # workspace default-members = [ "shadowquic" ]
  cargoBuildFlags = [ "-p" "shadowquic" ];
  doCheck = false;

  meta = {
    description = "0-RTT QUIC proxy with SNI camouflage (JLS)";
    homepage = "https://github.com/spongebob888/shadowquic";
    license = lib.licenses.mit;
    mainProgram = "shadowquic";
  };
})
