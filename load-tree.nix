{ lib }:
# Discover Nix modules in a directory tree:
# - Ignore entries starting with `_` and directories containing no Nix modules.
# - When `collapseDefaults` is enabled (default unless `defaultOnly` is set),
#   a directory containing `default.nix` is treated as a single module unit
#   (its `default.nix` is loaded and sibling helper files/assets are not scanned).
{ src, defaultOnly ? false, collapseDefaults ? (!defaultOnly), loader ? import, transform ? (_: value: value) }:
let
  hasNix = directory:
    lib.any
      (name:
        let type = (builtins.readDir directory).${name}; in
        !(lib.hasPrefix "_" name) && (
          (type == "regular" && lib.hasSuffix ".nix" name && (!defaultOnly || name == "default.nix")) ||
          (type == "directory" && hasNix (directory + "/${name}"))
        ))
      (builtins.attrNames (builtins.readDir directory));

  load = cursor: directory:
    let
      dirEntries = builtins.readDir directory;
    in
    if cursor != [ ] && collapseDefaults && (dirEntries."default.nix" or null) == "regular" then
      transform cursor (loader (directory + "/default.nix"))
    else
      let
        entries = lib.filterAttrs
          (name: type:
            !(lib.hasPrefix "_" name) && (
              (type == "directory" && hasNix (directory + "/${name}")) ||
              (type == "regular" && lib.hasSuffix ".nix" name &&
                (!defaultOnly || name == "default.nix"))
            ))
          dirEntries;
        loaded = lib.foldl'
          (acc: name:
            let
              type = entries.${name};
              key = if type == "directory" then name else lib.removeSuffix ".nix" name;
              path = directory + "/${name}";
              raw = if type == "directory" then load (cursor ++ [ key ]) path else loader path;
            in
            if acc ? ${key} then throw "Conflicting Nix file and directory names for '${key}' in ${toString directory}"
            else acc // { ${key} = raw; }
          )
          { }
          (builtins.attrNames entries);
      in
      transform cursor loaded;
in
load [ ] src
