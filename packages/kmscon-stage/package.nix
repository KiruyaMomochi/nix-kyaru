{
  lib,
  stdenvNoCC,
  python3,
  makeWrapper,
}:
let
  pythonEnv = python3.withPackages (ps: [
    ps.dbus-fast
  ]);
in
stdenvNoCC.mkDerivation {
  pname = "kmscon-stage";
  version = "0.1.0";

  src = lib.fileset.toSource {
    root = ./.;
    fileset = lib.fileset.unions [
      ./greetd_ipc.py
      ./stage.py
      ./test_stage.py
    ];
  };

  nativeBuildInputs = [ makeWrapper ];

  doCheck = true;
  checkPhase = ''
    runHook preCheck
    ${pythonEnv}/bin/python3 -B test_stage.py
    runHook postCheck
  '';

  installPhase = ''
    runHook preInstall
    mkdir -p $out/share/kmscon-stage $out/bin
    install -Dm644 greetd_ipc.py $out/share/kmscon-stage/greetd_ipc.py
    install -Dm755 stage.py $out/share/kmscon-stage/stage.py

    makeWrapper ${pythonEnv}/bin/python3 $out/bin/kmscon-stage \
      --add-flags "-B $out/share/kmscon-stage/stage.py" \
      --prefix PYTHONPATH : "$out/share/kmscon-stage"
    runHook postInstall
  '';

  meta = {
    description = "Unified kmscon boot river, reactive braille portrait, and greetd/TTY login stage";
    license = lib.licenses.mit;
    platforms = lib.platforms.linux;
    mainProgram = "kmscon-stage";
  };
}
