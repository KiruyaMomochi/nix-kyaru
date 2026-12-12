{ lib
, stdenvNoCC
, fetchurl
, unzip
, installFonts
}:
stdenvNoCC.mkDerivation rec {
  pname = "MapleMono-NF-TC";
  version = "8.0-beta.4";

  src = fetchurl {
    url = "https://github.com/subframe7536/maple-font/releases/download/v${version}/${pname}.zip";
    hash = "sha256-k8fmfW9Y87lzuduFxOAHToysVyG66ajcsWqUCjLATmA=";
  };

  sourceRoot = ".";
  nativeBuildInputs = [
    installFonts
    unzip
  ];

  meta = {
    description = "Open source Nerd Font Traditional Chinese monospace font with round corners and ligatures";
    homepage = "https://github.com/subframe7536/maple-font";
    license = lib.licenses.ofl;
    platforms = lib.platforms.all;
  };
}
