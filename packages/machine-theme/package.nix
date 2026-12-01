{ writeShellApplication, python3 }:
writeShellApplication {
  name = "machine-theme-apply";
  runtimeInputs = [ python3 ];
  text = ''
    exec python3 ${./apply.py} "$@"
  '';
}
