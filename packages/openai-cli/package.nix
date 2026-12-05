{
  lib,
  buildGoModule,
  fetchFromGitHub,
  installShellFiles,
}:
buildGoModule rec {
  pname = "openai-cli";
  version = "1.61.0";

  src = fetchFromGitHub {
    owner = "openai";
    repo = "openai-cli";
    tag = "v${version}";
    hash = "sha256-4YaaLmjYxN2dQBs1CyfZPvbHiRFA65s64+Hoky6cPXg=";
  };

  patches = [
    # Allow saving HTTPS URL image responses returned by OpenAI-compatible gateways
    # when b64_json is omitted or converted to external object-storage URLs.
    ./allow-https-url-save.patch
  ];

  vendorHash = "sha256-mD4TvXpQ4Q75jt8NUQtlNovZI1XwkqZbqVcaQbTU5tQ=";

  subPackages = [ "cmd/openai" ];
  env.CGO_ENABLED = 0;

  # Upstream cmd/openai integration tests spawn interactive PTYs that hang in
  # the Nix build sandbox; run unit tests for the patched imageoutput package instead.
  checkPhase = ''
    runHook preCheck
    go test ./internal/imageoutput
    runHook postCheck
  '';

  ldflags = [
    "-s"
    "-w"
    "-X github.com/openai/openai-cli/internal/updatenotice.releaseVersion=${version}"
  ];

  nativeBuildInputs = [ installShellFiles ];
  postInstall = ''
    installShellCompletion --cmd openai \
      --bash <("$out/bin/openai" @completion bash) \
      --fish <("$out/bin/openai" @completion fish) \
      --zsh <("$out/bin/openai" @completion zsh)
  '';

  meta = {
    description = "Official command-line interface for the OpenAI REST API";
    homepage = "https://github.com/openai/openai-cli";
    license = lib.licenses.asl20;
    mainProgram = "openai";
  };
}
