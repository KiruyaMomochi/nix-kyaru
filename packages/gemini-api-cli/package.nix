{
  lib,
  buildGoModule,
  fetchFromGitHub,
  installShellFiles,
}:
buildGoModule rec {
  pname = "gemini-api-cli";
  version = "0.6.0";

  src = fetchFromGitHub {
    owner = "google-gemini";
    repo = "gemini-api-cli";
    tag = "v${version}";
    hash = "sha256-EoFXeNuIZuRyuN2ejGjjz6KQJJTlNqEXA4OMWSI8R44=";
  };

  vendorHash = "sha256-3KlbZ+9OCH6rY4sMj6BEc4knA7BnhN7erET6Owy8GqM=";

  subPackages = [ "cmd/gemini-api" ];
  env.CGO_ENABLED = 0;

  ldflags = [
    "-s"
    "-w"
    "-X main.version=${version}"
    "-X main.buildTime=1970-01-01T00:00:00Z"
  ];

  nativeBuildInputs = [ installShellFiles ];
  postInstall = ''
    installShellCompletion --cmd gemini-api \
      --bash <("$out/bin/gemini-api" completion bash) \
      --fish <("$out/bin/gemini-api" completion fish) \
      --zsh <("$out/bin/gemini-api" completion zsh)
  '';

  meta = {
    description = "Command-line interface for the Gemini API and managed agents";
    homepage = "https://github.com/google-gemini/gemini-api-cli";
    license = lib.licenses.asl20;
    mainProgram = "gemini-api";
  };
}
