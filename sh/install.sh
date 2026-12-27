#!/bin/sh
set -eu

fail() {
	printf 'alexandria-cli: %s\n' "$*" >&2
	exit 1
}

repo=${ALEXANDRIA_REPO:-alexandria-proxy/alexandria-cli}
force=${ALEXANDRIA_FORCE:-0}
for arg in "$@"; do
	case "$arg" in
		-f|--force) force=1 ;;
		*) fail "unknown option: $arg" ;;
	esac
done

case "$(uname -s)" in
	Linux) os=linux; cfg=/etc/alexandria ;;
	Darwin) os=darwin; cfg=/usr/local/etc/alexandria ;;
	FreeBSD) os=freebsd; cfg=/usr/local/etc/alexandria ;;
	*) fail "unsupported OS: $(uname -s)" ;;
esac
case "$(uname -m)" in
	x86_64|amd64) arch=amd64 ;;
	aarch64|arm64) arch=arm64 ;;
	*) fail "unsupported architecture: $(uname -m)" ;;
esac

app=/usr/local/lib/alexandria
bin=/usr/local/bin
uid=$(id -u)

admin() {
	if [ "$uid" = 0 ]; then
		"$@"
	else
		doas "$@"
	fi
}

install_dir() {
	if [ "$1" != / ]; then
		parent=${1%/*}
		install_dir "${parent:-/}"
	fi
	if [ ! -e "$1" ] && [ ! -L "$1" ]; then
		admin install -d -m 755 "$1"
	fi
	[ "$(find "$1" -prune -type d -user 0 ! -perm -020 ! -perm -002 -print)" = "$1" ] ||
		fail "directory is not protected by root ownership: $1"
}

sha256_of() {
	if command -v sha256sum >/dev/null 2>&1; then
		sha256sum "$1" | awk '{ print $1 }'
	elif command -v sha256 >/dev/null 2>&1; then
		sha256 -q "$1"
	else
		shasum -a 256 "$1" | awk '{ print $1 }'
	fi
}

check_path() {
	if resolved=$(command -v alexandria-cli); then
		if [ ! "$resolved" -ef "$bin/alexandria-cli" ]; then
			printf 'alexandria-cli: PATH selects %s. Run %s/alexandria-cli.\n' "$resolved" "$bin" >&2
		fi
	else
		printf 'alexandria-cli: add %s to PATH.\n' "$bin" >&2
	fi
}

version=${ALEXANDRIA_VERSION:-}
if [ -z "$version" ]; then
	release=$(curl -fsSL "https://api.github.com/repos/$repo/releases?per_page=1")
	version=$(printf '%s\n' "$release" | sed -nE 's/^[[:space:]]*"tag_name":[[:space:]]*"([^"]+)".*/\1/p' | head -n 1)
fi
version=${version#v}
case "$version" in
	''|*[!0-9A-Za-z._-]*) fail "invalid release version for $repo" ;;
esac

if [ "$force" != 1 ] && [ -x "$app/alexandria-cli" ] &&
	[ "$(readlink "$bin/alexandria-cli" 2>/dev/null)" = "$app/alexandria-cli" ]; then
	current=$("$app/alexandria-cli" -version 2>/dev/null | awk 'NR == 1 { print $NF }')
	if [ "$current" = "$version" ]; then
		if [ ! -w "$cfg/config.conf" ]; then
			install_dir "$app"
			install_dir "$cfg"
			[ "$(find "$app/alexandria-cli" -prune -type f -user 0 ! -perm -020 ! -perm -002 -print)" = "$app/alexandria-cli" ] ||
				fail "executable is not protected by root ownership: $app/alexandria-cli"
			admin "$app/alexandria-cli" -dir "$cfg" -init-config
		fi
		printf 'alexandria-cli %s is already installed\n' "$version"
		check_path
		exit 0
	fi
fi

url="https://github.com/$repo/releases/download/v$version"
archive=alexandria-$os-$arch.tar.gz
tmp=$(mktemp -d)
trap 'rm -rf "$tmp"' EXIT

printf 'Downloading %s\n' "$archive"
curl -fLSs -o "$tmp/$archive" "$url/$archive"
if ! curl -fsSL -o "$tmp/digests.txt" "$url/digests.txt" 2>/dev/null; then
	curl -fsSL -o "$tmp/digests.txt" "$url/checksums.txt"
fi
want=$(awk -v file="$archive" '$2 == file || $2 == "*" file { print tolower($1) }' "$tmp/digests.txt")
[ -n "$want" ] && [ "$want" = "$(sha256_of "$tmp/$archive")" ] ||
	fail "checksum mismatch for $archive"

stage=$tmp/stage
mkdir "$stage"
tar -xzf "$tmp/$archive" -C "$stage" --no-same-owner --no-same-permissions

engines=xray
if [ "$os" != freebsd ]; then
	engines='xray sing-box'
fi
for file in alexandria-cli $engines; do
	[ -x "$stage/$file" ] && [ -f "$stage/$file" ] && [ ! -L "$stage/$file" ] ||
		fail "missing executable in $archive: $file"
done
for file in geoip.dat geosite.dat; do
	[ -f "$stage/$file" ] && [ ! -L "$stage/$file" ] || fail "missing file in $archive: $file"
done
[ "$("$stage/alexandria-cli" -version | awk 'NR == 1 { print $NF }')" = "$version" ] ||
	fail "unexpected client version in $archive"
"$stage/alexandria-cli" -dir "$tmp/config" -init-config

install_dir "$app"
install_dir "$bin"
install_dir "$cfg"
[ ! -d "$bin/alexandria-cli" ] || fail "install path is a directory: $bin/alexandria-cli"
for file in $engines; do
	admin install -m 755 "$stage/$file" "$app/$file"
done
for file in geoip.dat geosite.dat LICENSE; do
	if [ -f "$stage/$file" ]; then
		admin install -m 644 "$stage/$file" "$app/$file"
	fi
done
if [ -d "$stage/licenses" ]; then
	install_dir "$app/licenses"
	for file in "$stage/licenses/"*; do
		[ -f "$file" ] || continue
		admin install -m 644 "$file" "$app/licenses/${file##*/}"
	done
fi
admin install -m 755 "$stage/alexandria-cli" "$app/alexandria-cli"
admin "$app/alexandria-cli" -dir "$cfg" -init-config
admin ln -sf "$app/alexandria-cli" "$bin/alexandria-cli"
printf 'Installed alexandria-cli %s. Configuration: %s/config.conf\n' "$version" "$cfg"
check_path
