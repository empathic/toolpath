#!/usr/bin/env bash
# Build the flake packages bdelanghe/home pins for one system, at this checkout's commit, and export their
# closures as an unsigned file store, with manifest.json naming the rev and each out path. Run by
# .github/workflows/nix-pin-darwin.yml; home's pins/empathic/pin.sh downloads the result, holds each path to
# the out path its own evaluation gives, and only then signs it into the tailnet cache. Nothing here signs.
# The same script as empathic/clax's, plus the two ways pin.sh builds a pin other than from the tool's own flake:
#
#   NIX_PIN_NIXPKGS=github:nixos/nixpkgs/<rev>   the pin says "nixpkgs": "home": build through a wrapper flake whose
#       nixpkgs is home's locked nixpkgs and the tool's nixpkgs follows it, exactly as pin.sh writes it (not
#       --override-input, which drops self.rev). Must be home's flake.lock nixpkgs rev, or the paths differ and pin.sh
#       refuses them.
#   NIX_PIN_BUILDER=git+https://github.com/bdelanghe/empathic-nix?rev=<rev>  with NIX_PIN_NAME=<name>: the pin says
#       "builder": the repo has no flake of its own; the builder flake's <name> input is this checkout, its other tool
#       inputs are dropped. Needs NIX_PIN_NIXPKGS too.
#
# usage: scripts/nix-pin-export.sh <system> <rev> <out-dir> <package>...
set -euo pipefail
usage="usage: nix-pin-export.sh <system> <rev> <out-dir> <package>..."
system=${1:?$usage}
rev=${2:?$usage}
out=${3:?$usage}
shift 3
[ "$#" -gt 0 ] || { echo "$usage" >&2; exit 2; }
pkgs=("$@")
[[ "$rev" =~ ^[0-9a-f]{40}$ ]] || { echo "rev must be 40 hex digits: $rev" >&2; exit 2; }
head=$(git rev-parse HEAD)
[ "$head" = "$rev" ] || { echo "the checkout is at $head, not $rev" >&2; exit 2; }
[ -z "$(git status --porcelain)" ] || { echo "the checkout has changes: refusing to build a pin from it" >&2; exit 2; }

np=${NIX_PIN_NIXPKGS:-}
builder=${NIX_PIN_BUILDER:-}
build="."
if [ -n "$np" ]; then
  [[ "$np" =~ ^github:nixos/nixpkgs/[0-9a-f]{40}$ ]] || { echo "NIX_PIN_NIXPKGS must be github:nixos/nixpkgs/<40-hex>: $np" >&2; exit 2; }
  src="git+file://$PWD?rev=$rev"
  w=$(mktemp -d)
  if [ -n "$builder" ]; then
    [[ "$builder" =~ ^git\+https://github\.com/bdelanghe/empathic-nix\?rev=[0-9a-f]{40}$ ]] \
      || { echo "NIX_PIN_BUILDER must be git+https://github.com/bdelanghe/empathic-nix?rev=<40-hex>: $builder" >&2; exit 2; }
    name=${NIX_PIN_NAME:?NIX_PIN_NAME names this tool among the builder flake inputs}
    others=$(for i in toolpath lobby pathbase; do [ "$i" = "$name" ] || printf 'inputs.%s.follows = ""; ' "$i"; done)
    printf '{ inputs.nixpkgs.url = "%s"; inputs.src = { url = "%s"; flake = false; };\n  inputs.tool = { url = "%s"; inputs.nixpkgs.follows = "nixpkgs"; inputs.%s.follows = "src"; %s};\n  outputs = { tool, ... }: { inherit (tool) packages; }; }\n' \
      "$np" "$src" "$builder" "$name" "$others" > "$w/flake.nix"
  else
    printf '{ inputs.nixpkgs.url = "%s"; inputs.tool = { url = "%s"; inputs.nixpkgs.follows = "nixpkgs"; };\n  outputs = { tool, ... }: { inherit (tool) packages; }; }\n' \
      "$np" "$src" > "$w/flake.nix"
  fi
  build="path:$w"
elif [ -n "$builder" ]; then
  echo "NIX_PIN_BUILDER needs NIX_PIN_NIXPKGS (a builder pin builds against home's nixpkgs)" >&2; exit 2
fi

rm -rf "$out"
mkdir -p "$out"
built='{}'
paths=()
for p in "${pkgs[@]}"; do
  o=$(nix build --no-link --print-out-paths "$build#packages.$system.$p")
  nar=$(nix path-info --json "$o" | jq -r 'if type == "array" then .[0].narHash else .[].narHash end')
  echo "$p $o $nar" | tee -a "${GITHUB_STEP_SUMMARY:-/dev/null}"
  built=$(jq -c --arg p "$p" --arg o "$o" --arg n "$nar" '. + {($p): {path: $o, narHash: $n}}' <<<"$built")
  paths+=("$o")
done
nix copy --to "file://$out/store?compression=zstd" "${paths[@]}"
jq -n --arg rev "$rev" --arg s "$system" --arg np "$np" --arg b "$builder" --argjson built "$built" \
  '{rev: $rev, system: $s, nixpkgs: $np, builder: $b, packages: $built}' > "$out/manifest.json"
echo "exported ${#paths[@]} closures for $system at $rev to $out"
