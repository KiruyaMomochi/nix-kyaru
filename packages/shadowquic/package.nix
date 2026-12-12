{ lib
, rustPlatform
, fetchFromGitHub
, rust-jemalloc-sys
}:

rustPlatform.buildRustPackage (finalAttrs: {
  pname = "shadowquic";
  version = "0.4.15";

  src = fetchFromGitHub {
    owner = "spongebob888";
    repo = "shadowquic";
    tag = "v${finalAttrs.version}";
    hash = "sha256-EDzfJ0MNmAODG6fqRAHayLxRpHvF0lM/hvZhC0+hsYs=";
  };

  cargoHash = "sha256-LtJKLjoMmxZYWQzKVR9Ulfr2t9Pe4xNAm+CQqmItfGo=";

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
