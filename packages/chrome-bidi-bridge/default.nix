{
  lib,
  buildNpmPackage,
  importNpmLock,
}:
buildNpmPackage {
  pname = "chrome-bidi-bridge";
  version = "0.1.0";

  src = ./src;

  npmDeps = importNpmLock {
    npmRoot = ./src;
  };
  npmConfigHook = importNpmLock.npmConfigHook;

  dontNpmBuild = true;

  postPatch = ''
    chmod +x index.js
  '';

  meta = {
    description = "WebDriver BiDi to Chrome DevTools Protocol bridge using chromium-bidi";
    license = lib.licenses.asl20;
    mainProgram = "chrome-bidi-bridge";
  };
}
