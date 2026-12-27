#!/usr/bin/env bash

set -euo pipefail

cd "$(dirname "$0")/.."
root=$PWD
out="$root/dist"
mkdir -p "$out"
tmp=$(mktemp -d "$out/.release.XXXXXX")
trap 'rm -rf -- "$tmp"' EXIT

targets=(
	linux-amd64:x86_64-unknown-linux-gnu
	linux-arm64:aarch64-unknown-linux-gnu
	freebsd-amd64:x86_64-unknown-freebsd
	freebsd-arm64:aarch64-unknown-freebsd
	darwin-amd64:x86_64-apple-darwin
	darwin-arm64:aarch64-apple-darwin
)

bin_dir=${ALEXANDRIA_RELEASE_BIN_DIR:-}
core_dir=${ALEXANDRIA_RELEASE_CORE_DIR:-}
if [[ -z "$bin_dir" ]]; then
	target_dir=$(cargo metadata --locked --no-deps --format-version 1 | jq -er '.target_directory')
	build_args=()
	for entry in "${targets[@]}"; do
		build_args+=(--target "${entry#*:}")
	done
	cargo build --locked --release "${build_args[@]}"
fi

archives=()
for entry in "${targets[@]}"; do
	plat=${entry%%:*}
	target=${entry#*:}
	stage="$tmp/$plat"
	mkdir -p "$stage/licenses"

	if [[ -n "$bin_dir" ]]; then
		client="$bin_dir/$plat/alexandria-cli"
	else
		client="$target_dir/$target/release/alexandria-cli"
	fi

	if [[ -n "$core_dir" ]]; then
		cores="$core_dir/$plat"
	else
		cores="$tmp/cores/$plat"
		bash sh/fetchcore.sh --platform "$plat" "$cores"
	fi

	install -m 755 "$client" "$cores/xray" "$stage"
	install -m 644 LICENSE README.md "$cores/geoip.dat" "$cores/geosite.dat" "$stage"
	install -m 644 "$cores/licenses/Xray-core" "$stage/licenses"
	xray=$(jq -er --arg p "$plat" '.assets[$p].version // .version' sh/cores.json)
	printf 'Xray-core %s\n' "https://github.com/XTLS/Xray-core/archive/refs/tags/v$xray.tar.gz" > "$stage/licenses/SOURCES"
	if [[ "$plat" != freebsd-* ]]; then
		install -m 755 "$cores/sing-box" "$stage"
		install -m 644 "$cores/licenses/sing-box" "$stage/licenses"
		sbox=$(jq -er '.singbox.version' sh/cores.json)
		printf 'sing-box %s\n' "https://github.com/SagerNet/sing-box/archive/refs/tags/v$sbox.tar.gz" >> "$stage/licenses/SOURCES"
	fi

	archive="alexandria-$plat.tar.gz"
	tar -czf "$tmp/$archive" -C "$stage" .
	archives+=("$archive")
done

(
	cd "$tmp"
	if command -v sha256sum >/dev/null 2>&1; then
		sha256sum "${archives[@]}"
	elif command -v shasum >/dev/null 2>&1; then
		shasum -a 256 "${archives[@]}"
	else
		sha256 -r "${archives[@]}"
	fi
) > "$tmp/digests.txt"

for archive in "${archives[@]}" digests.txt; do
	mv -- "$tmp/$archive" "$out/$archive"
done
