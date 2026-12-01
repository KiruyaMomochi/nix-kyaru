{
  lib,
  buildGoModule,
  fetchFromGitHub,
}:
buildGoModule rec {
  pname = "vibium";
  version = "26.11.16";

  src = fetchFromGitHub {
    owner = "VibiumDev";
    repo = "vibium";
    rev = "83dad1d0348e8d45b0776934a00740848bb968ee";
    hash = "sha256-J6B7WGiZqHKpbDCc1JH4te8KzaVsHSV0a6H6lO55wvg=";
  };

  modRoot = "clicker";
  subPackages = [ "cmd/clicker" ];

  # Copy the go:embed assets from repo root into cmd/clicker (equivalent to `make embeds`)
  # in postPatch so both goModules vendoring and the build phase see them.
  postPatch = ''
    cp skills/browser/SKILL.md clicker/cmd/clicker/SKILL.md
    cp skills/check/SKILL.md clicker/cmd/clicker/CHECK_SKILL.md
    cp config/ai.env clicker/cmd/clicker/AI_ENV_TEMPLATE
    cp config/cloud-browser.env clicker/cmd/clicker/CLOUD_ENV_TEMPLATE
  '';

  vendorHash = "sha256-n9/8WWXnSyyIVIZfdyvaVHnjVvrcxMxWTwfY6TnphdI=";

  ldflags = [
    "-s"
    "-w"
    "-X main.version=${version}"
    "-X github.com/vibium/clicker/internal/api.Version=${version}"
  ];

  postInstall = ''
    mv "$out/bin/clicker" "$out/bin/vibium"
    ln -s vibium "$out/bin/bx"
  '';

  meta = {
    description = "WebDriver BiDi browser automation CLI (vibium / bx)";
    homepage = "https://github.com/VibiumDev/vibium";
    license = lib.licenses.asl20;
    mainProgram = "vibium";
  };
}
