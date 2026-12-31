set -euo pipefail

repo="daijro/camoufox"
target="${CAMOUFOX_BIN_VERSIONS:-packages/camoufox-bin/versions.json}"
if [ ! -f "$target" ]; then
  echo "camoufox-bin-update: $target not found (run from the repo root)" >&2
  exit 1
fi

if [ "$#" -gt 0 ]; then
  release="$(gh release view "$1" --repo "$repo" --json tagName,assets)"
else
  release="$(gh release view --repo "$repo" --json tagName,assets)"
fi

tag="$(jq -r '.tagName' <<<"$release")"
display="${tag#v}"
firefox="${display%%-*}"

x86_asset="$(jq -r '.assets[].name | select(endswith("lin.x86_64.zip"))' <<<"$release")"
arm_asset="$(jq -r '.assets[].name | select(endswith("lin.arm64.zip"))' <<<"$release")"
if [ -z "$x86_asset" ] || [ -z "$arm_asset" ]; then
  echo "camoufox-bin-update: could not find both Linux assets in $tag" >&2
  exit 1
fi

x86_version="${x86_asset#camoufox-}"
x86_version="${x86_version#camoucat-}"
x86_version="${x86_version%-lin.x86_64.zip}"
arm_version="${arm_asset#camoufox-}"
arm_version="${arm_version#camoucat-}"
arm_version="${arm_version%-lin.arm64.zip}"

sri() {
  echo "camoufox-bin-update: downloading $1" >&2
  nix store prefetch-file --json --name source --unpack \
    "https://github.com/$repo/releases/download/$tag/$1" | jq -er '.hash | select(startswith("sha256-"))'
}

echo "camoufox-bin-update: $tag (firefox $firefox)" >&2
x86_hash="$(sri "$x86_asset")"
arm_hash="$(sri "$arm_asset")"

updated="$(jq \
  --arg release "$tag" \
  --arg x86Version "$x86_version" --arg x86Hash "$x86_hash" \
  --arg armVersion "$arm_version" --arg armHash "$arm_hash" \
  '.release = $release
   | .sources."x86_64-linux" = { version: $x86Version, hash: $x86Hash }
   | .sources."aarch64-linux" = { version: $armVersion, hash: $armHash }' \
  "$target")"
tmp_target="$(mktemp "${target}.XXXXXX")"
trap 'rm -f "$tmp_target"' EXIT
printf '%s\n' "$updated" > "$tmp_target"
mv -f "$tmp_target" "$target"

echo "camoufox-bin-update: wrote $target" >&2
