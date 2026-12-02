{
  lib,
  kmscon,
  librime,
  makeFontsConf,
  dejavu_fonts,
  rime-data,
  formats,
  runCommand,
  schemas ? [
    "double_pinyin_flypy"
    "bopomofo_tw"
  ],
  pageSize ? 5,
}:
let
  defaultCustomYaml = (formats.yaml { }).generate "default.custom.yaml" {
    patch = {
      schema_list = map (schema: { inherit schema; }) schemas;
      "menu/page_size" = pageSize;
      "switcher/hotkeys" = [ "Control+grave" ];
      "ascii_composer/switch_key" = {
        Shift_L = "noop";
        Shift_R = "noop";
        Caps_Lock = "noop";
      };
    };
  };

  prebuiltRimeData =
    runCommand "kmscon-rime-data"
      {
        nativeBuildInputs = [ librime ];
      }
      ''
        mkdir -p $out/share/rime-data
        cp -r --no-preserve=mode ${rime-data}/share/rime-data/. $out/share/rime-data/
        cp ${defaultCustomYaml} $out/share/rime-data/default.custom.yaml
        rime_deployer --build $out/share/rime-data $out/share/rime-data $out/share/rime-data/build
      '';
in
kmscon.overrideAttrs (old: {
  pname = "kmscon-rime";
  doCheck = true;

  patches = (old.patches or [ ]) ++ [
    ./wiring.patch
    ./touchscreen-orientation.patch
    ./braille-blocks.patch
    ./vt-sync-mods.patch
    ./padding.patch
    ./asciinema-input.patch
    ./test-fixture.patch
    ./osc11-bg.patch
    ./touch-kbd.patch
  ];

  postPatch = (old.postPatch or "") + ''
    cp ${./ime.h} src/ime.h
    cp ${./ime.c} src/ime.c
    cp ${./touch_kbd.h} src/touch_kbd.h
    cp ${./touch_kbd.c} src/touch_kbd.c
  '';

  preCheck = (old.preCheck or "") + ''
    export FONTCONFIG_FILE=${makeFontsConf { fontDirectories = [ dejavu_fonts ]; }}
    export XDG_CACHE_HOME="$TMPDIR/fontconfig-cache"
    mkdir -p "$XDG_CACHE_HOME"
  '';

  buildInputs = (old.buildInputs or [ ]) ++ [
    librime
  ];

  mesonFlags = (old.mesonFlags or [ ]) ++ [
    (lib.mesonEnable "ime" true)
    (lib.mesonOption "ime_shared_dir" "${prebuiltRimeData}/share/rime-data")
  ];

  passthru = (old.passthru or { }) // {
    rimeData = prebuiltRimeData;
  };
})
