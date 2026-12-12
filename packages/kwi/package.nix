{ lib
, stdenv
, fetchFromGitLab
, cmake
, pkg-config
, libghostty-vt
, kdePackages
}:
let
  # nixpkgs now provides the released libghostty-vt with Kwi's required APIs.
  ghostty-vt = libghostty-vt;
in
stdenv.mkDerivation {
  pname = "kwi";
  version = "0.2.0";

  src = fetchFromGitLab {
    domain = "invent.kde.org";
    owner = "utilities";
    repo = "kwi";
    rev = "v0.2.0";
    hash = "sha256-y6zvJAw4SMQjE5wA1DxdN0r5chM/904OmBvAnKQOZms=";
  };

  nativeBuildInputs = [
    cmake
    pkg-config
    kdePackages.extra-cmake-modules
    kdePackages.wrapQtAppsHook
    kdePackages.qtshadertools
  ];

  buildInputs = (with kdePackages; [
    qtbase
    qtdeclarative
    qtsvg
    kcoreaddons
    kconfig
    kdbusaddons
    kguiaddons
    ki18n
    kirigami
    kpty
    kio
    knotifications
    kwindowsystem
    kparts
    kxmlgui
    kwidgetsaddons
    kirigami-addons
    kirigami-app-components
    kitemmodels
    qqc2-desktop-style
  ]) ++ [ ghostty-vt ];

  cmakeFlags = [ (lib.cmakeBool "BUILD_TESTING" false) ];

  passthru.libghostty-vt = ghostty-vt;

  meta = {
    description = "Modern and fast terminal for KDE Plasma, built on libghostty-vt";
    homepage = "https://invent.kde.org/utilities/kwi";
    license = with lib.licenses; [ gpl2Only gpl3Only lgpl21Only lgpl3Only ];
    mainProgram = "kwi";
    platforms = lib.platforms.linux;
  };
}
