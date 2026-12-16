#!/bin/bash
# Build ZhidieHost (default) or ZhidieDesk (ZB_FLAVOR=client) on a local arm64 Mac.
# Mirrors the aarch64 job of .github/workflows/zhidie-build-mac.yml, but signs with a fixed local
# certificate instead of ad-hoc, so macOS keeps Screen Recording / Accessibility across updates.
#
#   build_local.sh setup                       install the toolchain under $ZB (safe to rerun)
#   build_local.sh xcode <Xcode.xip>           unpack Xcode to $ZB/Xcode.app, print the admin steps
#   build_local.sh build <commit> <bridge.tgz>  fetch <commit> (full hash or branch), prepare,
#                                              vcpkg; then Rust, app and dmg if Xcode is ready
#                                              (otherwise a Rust warm-up; finish with `app`)
#   build_local.sh check <commit> <bridge.tgz>  compile the app and run Rust tests without signing or dmg
#   build_local.sh app                         finish the last `build`: app, tests, sign, dmg
#   build_local.sh signing-cert                create the signing certificate once (see ZB_SIGN_DIR)
#   build_local.sh env                         print exports, for: eval "$(build_local.sh env)"
#
# ZB        work root (default ~/zb). Its real path must be ASCII: libvpx's build (and others)
#           break when a symlink resolves to a non-ASCII volume name. On such a volume keep the
#           work root in a disk image, e.g. (no sudo needed):
#             hdiutil create -size 250g -type SPARSEBUNDLE -fs APFS -volname zhidiebuild <dir>/zb.sparsebundle
#             diskutil image attach --mountOptions nobrowse <dir>/zb.sparsebundle   # /Volumes/zhidiebuild
#             ln -sfn /Volumes/zhidiebuild ~/zb
# ZB_IMAGE  that image; attached automatically when $ZB is not reachable (after a reboot)
# ZB_PROXY  optional http proxy, used when github.com is not reachable directly (downloads fall
#           back to a direct connection)
# ZB_REPO   source repository (default https://github.com/fancr-code/zhidie-desk.git)
# ZB_MAINLINE_REPO  repository for the zhidie release branch (default GitHub, independent of origin)
# ZB_BUILD  required positive build number for build/check/app, embedded in Rust and the plist
# Xcode     $ZB/Xcode.app, /Applications/Xcode.app, or set DEVELOPER_DIR. It needs an admin once (see `xcode`).
# <bridge.tgz> holds the bridge-artifact-flutter-3.44 files of the same commit
#           (src/bridge_generated*.rs, flutter/lib/generated_bridge*.dart, */Runner/bridge_generated.h).
# ZB_SIGN_DIR  signing certificate (default $ZB/signing): keychain, its password, cert.pem and a
#           password-protected .p12 backup. macOS ties permissions to the certificate, so every release
#           must be signed with the same one: back the folder up, never regenerate it. `app` refuses to
#           build without it unless ZB_ADHOC=1 (ad-hoc: users must grant the permissions again).
# Output: $ZB/out/ZhidieHost-<version>-aarch64-b<ZB_BUILD>.dmg. Log: $ZB/logs/.
# For the client use ZB_FLAVOR=client (no ad-hoc signing).
# The DMG goes in $ZB/out/client-<ZB_BUILD>/.
set -euo pipefail

ZB="${ZB:-$HOME/zb}"
ZB_REPO="${ZB_REPO:-https://github.com/fancr-code/zhidie-desk.git}"
ZB_MAINLINE_REPO="${ZB_MAINLINE_REPO:-https://github.com/fancr-code/zhidie-desk.git}"
ZB_FLAVOR="${ZB_FLAVOR:-host}"
case "$ZB_FLAVOR" in
  host) APP_NAME=ZhidieHost; SCHEME=zhidiehost ;;
  client) APP_NAME=ZhidieDesk; SCHEME=zhidiedesk ;;
  *) echo "ZB_FLAVOR must be host or client" >&2; exit 2 ;;
esac
TAILSCALE_VERSION=v1.98.10
# v1.98.10/go.mod requires Go 1.26.5; SHA-256: https://go.dev/dl/?mode=json&include=all
GO_VER=1.26.5
GO_SHA=efb87ff28af9a188d0536ef5d42e63dd52ba8263cd7344a993cc48dd11dedb6a
LAN_CLI=zhidie-lan
LAN_DAEMON=zhidie-lan-service
ARCH=aarch64
APP_PATH="./flutter/build/macos/Build/Products/Release/$APP_NAME.app"
MIN_MACOS_VERSION=12.3
BUILD_FLAGS="--flutter --hwcodec --unix-file-copy-paste --screencapturekit"

# Defaults; `build` takes the values from the checked-out workflow instead.
FLUTTER_VER=3.44.9
RUST_VER=1.81
VCPKG_COMMIT=9e593bb18ea69cc5095e012465dcd675a822ed0d
CMAKE_VER=3.31.6
NINJA_VER=1.12.1
NASM_VER=2.16.03
NASM_SHA=0d29bcd8a5fc617333f4549c7c1f93d1866a4a0915c40359e0a8585bb1a5aa75
SED_VER=4.9
CREATE_DMG_VER=1.2.2
COCOAPODS_VER=1.16.2
PKGCONF_VER=2.3.0
PKGCONF_SHA=3a9080ac51d03615e7c1910a0a2a8df08424892b5f13b0628a204d3fcce0ea8b
RUBY_VER=3.4.5
RUBY_SHA=20fa657858e44a4b39171d6e4111f8a9716eb62a78ebbd1491d94f90bb7b830a

log() { printf '\n==> %s\n' "$*"; }
die() { printf 'ERROR: %s\n' "$*" >&2; exit 1; }

require_build() {
  [[ "${ZB_BUILD:-}" =~ ^[1-9][0-9]*$ ]] || die "build/check/app requires a positive integer ZB_BUILD"
  [ "${#ZB_BUILD}" -lt 19 ] || { [ "${#ZB_BUILD}" -eq 19 ] && [[ "$ZB_BUILD" < 9223372036854775808 ]]; } || die "ZB_BUILD exceeds i64"
  export ZHIDIE_BUILD="$ZB_BUILD"
}

attach_image() {
  if [ ! -d "$ZB/" ] && [ -n "${ZB_IMAGE:-}" ]; then
    diskutil image attach --mountOptions nobrowse "$ZB_IMAGE" >/dev/null
  fi
  [ -d "$ZB/" ] || die "$ZB is not reachable (set ZB_IMAGE to the disk image that holds it)"
  local real; real="$(cd -P "$ZB" && pwd)"
  if printf '%s' "$real" | LC_ALL=C grep -q '[^ -~]'; then die "the real path of $ZB is not ASCII: $real"; fi
  ZB="$real"   # tools resolve symlinks anyway (vcpkg warns on a mismatched VCPKG_ROOT)
  SRC="$ZB/src/zhidie-desk"
  PREPARED="$ZB/out/.prepared"
  LAST_COMMIT="$ZB/out/.last-commit"
  if [ "$ZB_FLAVOR" = client ]; then
    SRC="$ZB/src/zhidie-desk-client"
    PREPARED="$SRC/.prepared"
    LAST_COMMIT="$SRC/.last-commit"
  fi
}

zb_env() {
  mkdir -p "$ZB"/{tools/bin,dl,logs,out,tmp,vcpkg-downloads,vcpkg-bincache}
  export ZB
  export RUSTUP_HOME="$ZB/rust/rustup" CARGO_HOME="$ZB/rust/cargo"
  export GEM_HOME="$ZB/gems-$RUBY_VER" GEM_PATH="$ZB/gems-$RUBY_VER" CP_HOME_DIR="$ZB/cocoapods"
  export PUB_CACHE="$ZB/pub-cache"
  export VCPKG_ROOT="$ZB/vcpkg" VCPKG_DOWNLOADS="$ZB/vcpkg-downloads"
  export VCPKG_DEFAULT_BINARY_CACHE="$ZB/vcpkg-bincache" VCPKG_DISABLE_METRICS=1
  export CARGO_NET_GIT_FETCH_WITH_CLI=true CARGO_NET_RETRY=10
  export LANG=en_US.UTF-8 LC_ALL=en_US.UTF-8   # CocoaPods needs a UTF-8 locale
  export PATH="$ZB/tools/bin:$ZB/flutter/$FLUTTER_VER/bin:$CARGO_HOME/bin:$GEM_HOME/bin:$ZB/tools/ruby-$RUBY_VER/bin:/usr/bin:/bin:/usr/sbin:/sbin"
  if [ -z "${DEVELOPER_DIR:-}" ]; then
    local x
    for x in "$ZB/Xcode.app" /Applications/Xcode.app; do
      if [ -d "$x/Contents/Developer" ]; then export DEVELOPER_DIR="$x/Contents/Developer"; break; fi
    done
  fi
  if [ -n "${DEVELOPER_DIR:-}" ]; then
    export LIBCLANG_PATH="$DEVELOPER_DIR/Toolchains/XcodeDefault.xctoolchain/usr/lib"
  else
    export LIBCLANG_PATH=/Library/Developer/CommandLineTools/usr/lib
  fi
  if [ -n "${ZB_PROXY:-}" ]; then
    export http_proxy="$ZB_PROXY" https_proxy="$ZB_PROXY" HTTP_PROXY="$ZB_PROXY" HTTPS_PROXY="$ZB_PROXY"
    # Hosts seen to fail through a proxy but work directly.
    export no_proxy=localhost,127.0.0.1,ftp.gnu.org,nasm.us,www.nasm.us
    export NO_PROXY="$no_proxy"
  fi
}

fetch() { # url dest; through the proxy (if any), then direct
  [ -s "$2" ] && return 0
  local opts=(-fsSL --retry 4 --retry-all-errors --retry-delay 3 --connect-timeout 20 -o "$2.part")
  curl "${opts[@]}" "$1" || curl --noproxy '*' "${opts[@]}" "$1" || die "download failed: $1"
  mv "$2.part" "$2"
}
sha_ok() { echo "$2  $1" | shasum -a 256 -c - >/dev/null || die "checksum mismatch: $1"; }
git_retry() { local i; for i in 1 2 3 4 5; do git "$@" && return 0; echo "git $1 failed, retry $i" >&2; sleep 5; done; return 1; }

# One build at a time: both flavors share the toolchain, and a second checkout would replace the source
# of a running build. mkdir is atomic; a lock left by a dead process is taken over.
build_lock() {
  local lock="$ZB/out/.build.lock" owner
  if ! mkdir "$lock" 2>/dev/null; then
    owner=$(cat "$lock/pid" 2>/dev/null || true)
    if [ -z "$owner" ] || kill -0 "$owner" 2>/dev/null; then
      die "另一个构建正在运行（进程 ${owner:-未知}）。确认没有在运行后删除 ${lock} 再试"
    fi
    rm -f "$lock/pid"
  fi
  echo $$ > "$lock/pid"
  trap 'rm -rf "$ZB/out/.build.lock"' EXIT
}

xcode_ready() {
  [ -n "${DEVELOPER_DIR:-}" ] && [ -x "$DEVELOPER_DIR/usr/bin/xcodebuild" ] &&
    "$DEVELOPER_DIR/usr/bin/xcodebuild" -version >/dev/null 2>&1 &&
    "$DEVELOPER_DIR/usr/bin/xcodebuild" -checkFirstLaunchStatus >/dev/null 2>&1
}

# --- toolchain ----------------------------------------------------------------------------------
setup_go() {
  local d="$ZB/tools/go-$GO_VER" f="go$GO_VER.darwin-arm64.tar.gz"
  [ -x "$d/bin/go" ] && return 0
  log "Go $GO_VER"
  fetch "https://go.dev/dl/$f" "$ZB/dl/$f"
  sha_ok "$ZB/dl/$f" "$GO_SHA"
  rm -rf "$d.part"; mkdir -p "$d.part"
  tar -xzf "$ZB/dl/$f" -C "$d.part" --strip-components 1
  mv "$d.part" "$d"
}

lan_cache() {
  if [ "$ZB_FLAVOR" = host ]; then echo "$ZB/dl/zhidie-lan-$TAILSCALE_VERSION"
  else echo "$ZB/dl/$APP_NAME-lan-$TAILSCALE_VERSION"; fi
}

build_lan() (
  local cache patch="darwin-arm64-go$GO_VER-$LAN_DAEMON-$LAN_CLI-2"
  cache=$(lan_cache)
  local resolver="search.${SCHEME}lan" socket="/Library/Application Support/$APP_NAME/lan/tailscaled.sock"
  if [ "$ZB_FLAVOR" = host ]; then
    patch="darwin-arm64-go$GO_VER-rename-3"
    resolver=search.zhidielan
    socket=/var/run/ZhidieHost-lan/tailscaled.sock
  fi
  if [ -x "$cache/$LAN_DAEMON" ] && [ -x "$cache/$LAN_CLI" ] &&
     [ -s "$cache/LICENSE-tailscale.txt" ] && [ "$(cat "$cache/.built" 2>/dev/null)" = "$patch" ]; then
    return 0
  fi
  setup_go
  log "Build Zhidie LAN $TAILSCALE_VERSION (darwin/arm64)"
  local go="$ZB/tools/go-$GO_VER/bin/go" work="$cache.part" module
  export GOROOT="$ZB/tools/go-$GO_VER" GOTOOLCHAIN=local GOWORK=off GO111MODULE=on
  export GOPATH="$ZB/go" GOMODCACHE="$ZB/go/pkg/mod" GOCACHE="$ZB/go/build-cache"
  export GOOS=darwin GOARCH=arm64 CGO_ENABLED=0
  module=$(cd "$ZB/tmp" && "$go" mod download -json "tailscale.com@$TAILSCALE_VERSION" |
    python3 -c 'import json,sys; print(json.load(sys.stdin)["Dir"])')
  [ -d "$module" ] || die "tailscale module download returned no source directory"
  rm -rf "$work"; mkdir -p "$work"
  cp -R "$module" "$work/tailscale"; chmod -R u+w "$work/tailscale"
  cd "$work"
  ts_rename() { # Same pre/post line-count checks as zhidie-build.yml; fail on upstream drift.
    local f="tailscale/$1"
    if [ "$(grep -cF -- "$2" "$f")" != "$4" ]; then
      die "$1 no longer has $4 line(s) with $2; update the patch"
    fi
    OLD="$2" NEW="$3" perl -pi -e 's/\Q$ENV{OLD}\E/$ENV{NEW}/g' "$f"
    if grep -qF -- "$2" "$f" || [ "$(grep -cF -- "$3" "$f")" != "$4" ]; then
      die "$1: renaming $2 failed"
    fi
  }
  ts_rename net/tsaddr/tsaddr.go 'netaddr.IPv4(100, 100, 100, 100)' 'netaddr.IPv4(100, 88, 255, 253)' 1
  ts_rename net/tsaddr/tsaddr.go '"100.100.100.100"' '"100.88.255.253"' 2
  ts_rename net/tsaddr/tsaddr.go 'fd7a:115c:a1e0' 'fd60:c5c:8b6' 5
  # Darwin still removes resolver files when accept-dns=false. Own only our header/search file.
  ts_rename net/dns/manager_darwin.go '"# Added by tailscaled\n"' '"# Added by '"$LAN_DAEMON"'\n"' 1
  ts_rename net/dns/manager_darwin.go '"search.tailscale"' '"'"$resolver"'"' 1
  # Do not read the official daemon's env file, or discover its GUI's root-owned token directory.
  ts_rename envknob/envknob.go 'return []string{"/etc/tailscale/tailscaled-env.txt"}' 'return []string{filepath.Join(os.Getenv("TS_LOGS_DIR"), "tailscaled-env.txt")}' 2
  ts_rename safesocket/safesocket_darwin.go '"/Library/Tailscale"' 'os.Getenv("TS_LOGS_DIR")' 1
  # Both invocations also pass explicit --socket/--statedir; isolate their defaults as well.
  ts_rename paths/paths.go '"/var/run/tailscaled.socket"' '"'"$socket"'"' 1
  ts_rename paths/paths_unix.go '"/Library/Tailscale/tailscaled.state"' 'filepath.Join(os.Getenv("TS_LOGS_DIR"), "tailscaled.state")' 1
  (cd tailscale && "$go" build -trimpath -tags ts_omit_clientupdate -o ../bin/ ./cmd/tailscaled ./cmd/tailscale)
  mv bin/tailscaled "$LAN_DAEMON"; mv bin/tailscale "$LAN_CLI"
  cp tailscale/LICENSE LICENSE-tailscale.txt
  printf '%s\n' "$patch" > .built
  rm -rf tailscale bin
  cd "$ZB/dl"
  rm -rf "$cache"; mv "$work" "$cache"
)

setup_cmake() {
  [ -x "$ZB/tools/cmake-$CMAKE_VER/CMake.app/Contents/bin/cmake" ] || {
    log "CMake $CMAKE_VER"
    local f="cmake-$CMAKE_VER-macos-universal.tar.gz" base="https://cmake.org/files/v${CMAKE_VER%.*}"
    fetch "$base/$f" "$ZB/dl/$f"
    fetch "$base/cmake-$CMAKE_VER-SHA-256.txt" "$ZB/dl/cmake-$CMAKE_VER-SHA-256.txt"
    sha_ok "$ZB/dl/$f" "$(grep " $f\$" "$ZB/dl/cmake-$CMAKE_VER-SHA-256.txt" | cut -d' ' -f1)"
    rm -rf "$ZB/tools/cmake-$CMAKE_VER"; mkdir -p "$ZB/tools/cmake-$CMAKE_VER"
    tar -xzf "$ZB/dl/$f" -C "$ZB/tools/cmake-$CMAKE_VER" --strip-components 1
  }
  local b; for b in cmake ctest cpack; do ln -sf "../cmake-$CMAKE_VER/CMake.app/Contents/bin/$b" "$ZB/tools/bin/$b"; done
}

setup_ninja() {
  [ -x "$ZB/tools/bin/ninja" ] && return 0
  log "ninja $NINJA_VER"
  fetch "https://github.com/ninja-build/ninja/releases/download/v$NINJA_VER/ninja-mac.zip" "$ZB/dl/ninja-$NINJA_VER-mac.zip"
  unzip -oq "$ZB/dl/ninja-$NINJA_VER-mac.zip" -d "$ZB/tools/bin"
  chmod +x "$ZB/tools/bin/ninja"
}

setup_nasm() { # NASM 2.x: the multimedia libraries reject 3.x (see the workflow)
  [ -x "$ZB/tools/bin/nasm" ] && return 0
  log "NASM $NASM_VER"
  local f="nasm-$NASM_VER-macosx.zip"
  fetch "https://www.nasm.us/pub/nasm/releasebuilds/$NASM_VER/macosx/$f" "$ZB/dl/$f"
  sha_ok "$ZB/dl/$f" "$NASM_SHA"
  rm -rf "$ZB/tmp/nasm"; unzip -oq "$ZB/dl/$f" -d "$ZB/tmp/nasm"
  cp "$ZB/tmp/nasm/nasm-$NASM_VER/nasm" "$ZB/tmp/nasm/nasm-$NASM_VER/ndisasm" "$ZB/tools/bin/"
}

setup_gsed() { # GNU sed: the 3.44 source patch script needs `sed -i` without a suffix
  [ -x "$ZB/tools/gnu/bin/sed" ] && return 0
  log "GNU sed $SED_VER"
  local f="sed-$SED_VER.tar.xz"
  fetch "https://ftp.gnu.org/gnu/sed/$f" "$ZB/dl/$f"
  rm -rf "$ZB/tmp/sed-$SED_VER"; tar -xJf "$ZB/dl/$f" -C "$ZB/tmp"
  (cd "$ZB/tmp/sed-$SED_VER" && ./configure --quiet --prefix="$ZB/tools/gnu" --disable-nls &&
    make -s -j"$(sysctl -n hw.ncpu)" && make -s install)
  ln -sf ../gnu/bin/sed "$ZB/tools/bin/gsed"
}

setup_pkgconf() { # vcpkg_fixup_pkgconfig needs pkg-config on PATH (the CI runners have one)
  [ -x "$ZB/tools/bin/pkg-config" ] && return 0
  log "pkgconf $PKGCONF_VER"
  local f="pkgconf-$PKGCONF_VER.tar.xz"
  fetch "https://distfiles.ariadne.space/pkgconf/$f" "$ZB/dl/$f"
  sha_ok "$ZB/dl/$f" "$PKGCONF_SHA"
  rm -rf "$ZB/tmp/pkgconf-$PKGCONF_VER"; tar -xJf "$ZB/dl/$f" -C "$ZB/tmp"
  (cd "$ZB/tmp/pkgconf-$PKGCONF_VER" && ./configure --quiet --prefix="$ZB/tools/pkgconf" &&
    make -s -j"$(sysctl -n hw.ncpu)" && make -s install)
  ln -sf ../pkgconf/bin/pkgconf "$ZB/tools/bin/pkgconf"
  ln -sf ../pkgconf/bin/pkgconf "$ZB/tools/bin/pkg-config"
  pkg-config --version
}

setup_create_dmg() {
  local d="$ZB/tools/create-dmg-$CREATE_DMG_VER"
  [ -x "$d/create-dmg" ] || {
    log "create-dmg $CREATE_DMG_VER"
    fetch "https://codeload.github.com/create-dmg/create-dmg/tar.gz/refs/tags/v$CREATE_DMG_VER" "$ZB/dl/create-dmg-$CREATE_DMG_VER.tar.gz"
    rm -rf "$d"; mkdir -p "$d"
    tar -xzf "$ZB/dl/create-dmg-$CREATE_DMG_VER.tar.gz" -C "$d" --strip-components 1
    # As the workflow: more unmount attempts.
    "$ZB/tools/bin/gsed" -i -e 's/MAXIMUM_UNMOUNTING_ATTEMPTS=3/MAXIMUM_UNMOUNTING_ATTEMPTS=7/' "$d/create-dmg"
  }
  # A wrapper, not a symlink: create-dmg finds support/ next to the path it was started from.
  rm -f "$ZB/tools/bin/create-dmg"
  printf '#!/bin/sh\nexec "%s/create-dmg" "$@"\n' "$d" > "$ZB/tools/bin/create-dmg"
  chmod +x "$ZB/tools/bin/create-dmg"
}

setup_rust() {
  if [ ! -x "$CARGO_HOME/bin/rustup" ]; then
    log "rustup"
    fetch https://static.rust-lang.org/rustup/dist/aarch64-apple-darwin/rustup-init "$ZB/dl/rustup-init"
    chmod +x "$ZB/dl/rustup-init"
    "$ZB/dl/rustup-init" -y --no-modify-path --profile minimal --default-toolchain none
  fi
  log "Rust $RUST_VER"
  rustup toolchain install "$RUST_VER" --profile minimal -c rustfmt --target aarch64-apple-darwin
  rustup default "$RUST_VER"
}

setup_flutter() {
  local d="$ZB/flutter/$FLUTTER_VER"
  if [ ! -x "$d/bin/flutter" ]; then
    log "Flutter $FLUTTER_VER"
    local f="flutter_macos_arm64_$FLUTTER_VER-stable.zip"
    fetch "https://storage.googleapis.com/flutter_infra_release/releases/stable/macos/$f" "$ZB/dl/$f"
    rm -rf "$d.part"; mkdir -p "$d.part"
    unzip -q "$ZB/dl/$f" -d "$d.part"
    mv "$d.part/flutter" "$d"; rmdir "$d.part"
  fi
  flutter --suppress-analytics config --no-analytics >/dev/null
  dart --disable-analytics >/dev/null 2>&1 || true
  # As the workflow: keep CocoaPods (3.44 turns on Swift Package Manager by default).
  flutter --suppress-analytics config --no-enable-swift-package-manager
  # As the workflow "Workaround for flutter issue" (once per SDK).
  if [ ! -f "$d/.zhidie-frames-patched" ]; then
    local f2="$d/packages/flutter/lib/src/scheduler/binding.dart"
    "$ZB/tools/bin/gsed" -i -e 's/_setFramesEnabledState(false);/\/\/_setFramesEnabledState(false);/g' "$f2"
    grep -n '_setFramesEnabledState(false);' "$f2"
    touch "$d/.zhidie-frames-patched"
  fi
  flutter --suppress-analytics precache --macos
}

setup_ruby() { # CocoaPods' dependencies need Ruby >= 3.3; the system Ruby is 2.6
  [ -x "$ZB/tools/ruby-$RUBY_VER/bin/ruby" ] || {
    log "Ruby $RUBY_VER (Homebrew portable-ruby, relocatable)"
    local f="portable-ruby-$RUBY_VER.arm64_big_sur.bottle.tar.gz"
    fetch "https://github.com/Homebrew/homebrew-portable-ruby/releases/download/$RUBY_VER/$f" "$ZB/dl/$f"
    sha_ok "$ZB/dl/$f" "$RUBY_SHA"
    rm -rf "$ZB/tmp/portable-ruby"; tar -xzf "$ZB/dl/$f" -C "$ZB/tmp"
    rm -rf "$ZB/tools/ruby-$RUBY_VER"; mv "$ZB/tmp/portable-ruby/$RUBY_VER" "$ZB/tools/ruby-$RUBY_VER"
  }
  ruby -v
}

setup_cocoapods() {
  if ! "$GEM_HOME/bin/pod" --version 2>/dev/null | grep -qx "$COCOAPODS_VER"; then
    log "CocoaPods $COCOAPODS_VER"
    gem install --no-document --install-dir "$GEM_HOME" --bindir "$GEM_HOME/bin" "cocoapods:$COCOAPODS_VER"
  fi
  pod --version
}

setup_vcpkg() {
  if [ ! -d "$VCPKG_ROOT/.git" ]; then
    log "vcpkg clone"
    git_retry clone https://github.com/microsoft/vcpkg.git "$VCPKG_ROOT"
  fi
  if [ "$(git -C "$VCPKG_ROOT" rev-parse HEAD)" != "$VCPKG_COMMIT" ]; then
    git -C "$VCPKG_ROOT" cat-file -e "$VCPKG_COMMIT^{commit}" 2>/dev/null || git_retry -C "$VCPKG_ROOT" fetch origin
    git -C "$VCPKG_ROOT" checkout -q -f "$VCPKG_COMMIT"
    rm -f "$VCPKG_ROOT/vcpkg"
  fi
  [ -x "$VCPKG_ROOT/vcpkg" ] || "$VCPKG_ROOT/bootstrap-vcpkg.sh" -disableMetrics
}

setup_all() {
  setup_gsed; setup_cmake; setup_ninja; setup_nasm; setup_pkgconf
  if [ "$cmd" != check ]; then setup_create_dmg; fi
  setup_rust; setup_flutter; setup_ruby; setup_cocoapods; setup_vcpkg
  if [ "$ZB_FLAVOR" = host ]; then setup_go; fi
}

do_setup() {
  setup_all
  log "toolchain ready under $ZB"
  if xcode_ready; then "$DEVELOPER_DIR/usr/bin/xcodebuild" -version
  else echo "Xcode: not ready (see: build_local.sh xcode <Xcode.xip>)"; fi
}

# --- build --------------------------------------------------------------------------------------
wf_value() { # KEY -> value from the checked-out workflow
  grep -m1 "^  $1:" "$SRC/.github/workflows/zhidie-build-mac.yml" | sed -E 's/^[^:]+: *"?([^"]*)"?.*/\1/'
}

read_versions() {
  FLUTTER_VER="$(wf_value FLUTTER_MACOS_ARM_VERSION)"; RUST_VER="$(wf_value MAC_RUST_VERSION)"
  VCPKG_COMMIT="$(wf_value VCPKG_COMMIT_ID)"
  [ -n "$FLUTTER_VER" ] && [ -n "$RUST_VER" ] && [ -n "$VCPKG_COMMIT" ] || die "cannot read versions from the workflow"
  zb_env   # PATH depends on FLUTTER_VER
  echo "workflow versions: Flutter $FLUTTER_VER, Rust $RUST_VER, vcpkg $VCPKG_COMMIT"
}

# Only the tip's hash is needed: a commit that HEAD contains is already in the local history, so nothing
# is downloaded. Braces matter: macOS's bash 3.2 takes a following Chinese character for part of the name.
require_mainline() {
  local head tip reason
  head=$(git -C "$SRC" rev-parse --verify 'HEAD^{commit}') || die "无法确认待构建提交 HEAD。请先合并主线 zhidie"
  tip=$(git_retry ls-remote --exit-code "$ZB_MAINLINE_REPO" refs/heads/zhidie | cut -f1) || tip=""
  [[ "$tip" =~ ^[0-9a-f]{40}$ ]] \
    || die "无法获取主线 zhidie 的最新提交，待构建提交 ${head}。请检查网络；若不含最新主线，请先合并主线"
  if git -C "$SRC" cat-file -e "${tip}^{commit}" 2>/dev/null && git -C "$SRC" merge-base --is-ancestor "$tip" "$head"; then
    return 0
  fi
  reason="待构建提交 ${head} 不包含主线 zhidie 的最新提交 ${tip}"
  if [ "$(git -C "$SRC" rev-parse --is-shallow-repository)" = true ]; then
    reason="${reason}（本地历史不完整，也可能是历史太浅）"
  fi
  die "${reason}。请先合并主线"
}

checkout() { # commit
  log "source $1"
  if [ ! -d "$SRC/.git" ]; then
    mkdir -p "$SRC"; git -C "$SRC" init -q; git -C "$SRC" remote add origin "$ZB_REPO"
  fi
  # Keep ancestry for the release check, including both parents of a local merge.
  git_retry -C "$SRC" fetch --depth 256 origin "$1"
  git -C "$SRC" checkout -q -f --detach FETCH_HEAD
  require_mainline
  # Clean like a fresh clone, but keep cargo's target/ so rebuilds are incremental.
  git -C "$SRC" clean -ffdxq -e /target
  git -C "$SRC" submodule sync -q --recursive
  git_retry -C "$SRC" submodule update --init --recursive --depth 1 --force
  git -C "$SRC" submodule foreach -q --recursive 'git clean -ffdxq'
  git -C "$SRC" log -1 --format='%H %s'
  git -C "$SRC" rev-parse HEAD > "$LAST_COMMIT"
}

# Same release version as res/zhidie/ci/set_version.ps1 gives the Windows build: 1.5.<build>.
stamp_version() { # build
  [[ "$1" =~ ^[1-9][0-9]*$ ]] || die "ZB_BUILD must be a positive integer"
  log "Release version 1.5.$1"
  python3 - "$1" <<'PY'
import re, sys
version = "1.5." + sys.argv[1]
def stamp(path, pattern, expected=1):
    text = open(path, encoding="utf-8").read()
    if len(re.findall(pattern, text)) != expected:
        sys.exit(f"stamp_version: {path}: expected {expected} release version fields")
    open(path, "w", encoding="utf-8").write(re.sub(pattern, lambda m: m.group(1) + version, text))
cargo = r'version = ")[0-9]+\.[0-9]+\.[0-9]+(?="\r?$)'
stamp("Cargo.toml", r'(?m)^(\[package\]\r?\nname = "rustdesk"\r?\n' + cargo)
stamp("libs/portable/Cargo.toml", r'(?m)^(\[package\]\r?\nname = "rustdesk-portable-packer"\r?\n' + cargo)
stamp("flutter/pubspec.yaml", r'(?m)^(version: )[0-9]+\.[0-9]+\.[0-9]+(?=(?:\+[0-9]+)?\r?$)')
stamp("Cargo.lock", r'(?m)^(\[\[package\]\]\r?\nname = "rustdesk(?:-portable-packer)?"\r?\n' + cargo, 2)
print("stamp_version:", version)
PY
}

do_build() { # commit bridge.tgz
  [ $# -eq 2 ] || die "usage: build_local.sh $cmd <commit> <bridge.tgz>"
  local commit="$1" bridge; bridge="$(cd "$(dirname "$2")" && pwd)/$(basename "$2")"
  [ -s "$bridge" ] || die "bridge archive not found: $2"
  if [[ "$commit" =~ ^[0-9a-f]+$ ]] && [ ${#commit} -ne 40 ]; then
    die "give the full 40-character commit hash (or a branch name)"
  fi
  rm -f "$PREPARED"   # a failed build or a check must not leave an older source marked ready for `app`
  checkout "$commit"
  cd "$SRC"
  read_versions
  setup_all   # quick when everything is installed; picks up version changes from the workflow

  log "Patch RustDesk sources for Flutter 3.44"
  PATH="$ZB/tools/gnu/bin:$PATH" bash .github/patches/apply_flutter_3.44_source_patches.sh

  log "flutter pub get --enforce-lockfile"
  (cd flutter && flutter --suppress-analytics pub get --enforce-lockfile)

  log "Restore bridge files"
  tar -xzf "$bridge" -C "$SRC"
  test -s src/bridge_generated.rs && test -s flutter/lib/generated_bridge.dart && test -s flutter/macos/Runner/bridge_generated.h

  log "Apply $ZB_FLAVOR brand"
  if [ "$ZB_FLAVOR" = client ]; then
    python3 res/zhidie/apply_brand.py --mac
    stamp_version "${ZB_BUILD:?client builds need ZB_BUILD}"
  else
    python3 res/zhidie/apply_brand.py --host --mac

    log "Host monitor script tests"
    bash res/zhidie/hostmon/test_hostmon.sh
  fi

  log "Generate AppIcon.icns"
  local iconset="$ZB/tmp/$APP_NAME.iconset" size double
  rm -rf "$iconset"; mkdir -p "$iconset"
  for size in 16 32 128 256 512; do
    sips -z "$size" "$size" res/zhidie/icons/mac-icon.png --out "$iconset/icon_${size}x${size}.png" >/dev/null
    double=$((size * 2))
    sips -z "$double" "$double" res/zhidie/icons/mac-icon.png --out "$iconset/icon_${size}x${size}@2x.png" >/dev/null
  done
  iconutil -c icns "$iconset" -o flutter/macos/Runner/AppIcon.icns

  log "vcpkg install"
  if ! "$VCPKG_ROOT/vcpkg" install --x-install-root="$VCPKG_ROOT/installed"; then
    find "$VCPKG_ROOT/buildtrees" -name '*.log' -newer "$LAST_COMMIT" -print | head -20
    die "vcpkg install failed"
  fi

  log "Minimum macOS $MIN_MACOS_VERSION"
  local gs="$ZB/tools/bin/gsed"
  "$gs" -i -e "s/MACOSX_DEPLOYMENT_TARGET\=[0-9]*.[0-9]*/MACOSX_DEPLOYMENT_TARGET=${MIN_MACOS_VERSION}/" build.py
  "$gs" -i -e "s/platform :osx, '.*'/platform :osx, '${MIN_MACOS_VERSION}'/" flutter/macos/Podfile
  "$gs" -i -e "s/osx_minimum_system_version = \"[0-9]*.[0-9]*\"/osx_minimum_system_version = \"${MIN_MACOS_VERSION}\"/" Cargo.toml
  "$gs" -i -e "s/MACOSX_DEPLOYMENT_TARGET = [0-9]*.[0-9]*;/MACOSX_DEPLOYMENT_TARGET = ${MIN_MACOS_VERSION};/" flutter/macos/Runner.xcodeproj/project.pbxproj

  if [ "$cmd" = build ]; then git rev-parse HEAD > "$PREPARED"; fi
  if [ "$cmd" = check ] || xcode_ready; then do_app; return; fi

  # Without Xcode: compile what we can now. cidre (screencapturekit) runs xcodebuild in its build
  # script, so this stops there; build.py's own cargo run in `app` finishes the rest.
  log "Rust build (warm-up; Xcode is not ready)"
  show_versions
  local features; features="$(./build.py $BUILD_FLAGS --print-features 2>/dev/null | tail -1)"
  echo "features: $features"
  if MACOSX_DEPLOYMENT_TARGET=$MIN_MACOS_VERSION cargo build --keep-going --locked --features "$features" --release; then
    log "Rust build done."
  else
    log "Rust build stopped (expected without Xcode: cidre needs xcodebuild)."
  fi
  log "Prepared. After Xcode's admin steps, run: build_local.sh app"
}

# Newer Xcode (27) rejects pod targets below macOS 12.0, and several pods still declare 10.13-10.15.
# Raise every pod target to the app's minimum in the checkout's Podfile (idempotent).
pods_min_target() {
  local pf=flutter/macos/Podfile anchor='    flutter_additional_macos_build_settings(target)'
  grep -q 'zb: pod deployment target' "$pf" && return 0
  grep -qxF "$anchor" "$pf" || die "Podfile post_install anchor not found"
  local snip="$ZB/tmp/podfile-min-target.rb"
  cat > "$snip" <<EOS
    # zb: pod deployment target
    target.build_configurations.each do |c|
      if Gem::Version.new(c.build_settings['MACOSX_DEPLOYMENT_TARGET'] || '0') < Gem::Version.new('$MIN_MACOS_VERSION')
        c.build_settings['MACOSX_DEPLOYMENT_TARGET'] = '$MIN_MACOS_VERSION'
      end
    end
EOS
  "$ZB/tools/bin/gsed" -i "/^ *flutter_additional_macos_build_settings(target)\$/r $snip" "$pf"
  grep -q 'zb: pod deployment target' "$pf" || die "Podfile patch failed"
}

show_versions() {
  clang --version | head -1; rustup -V 2>/dev/null; rustup default; cargo -V; rustc -V
  flutter --version --suppress-analytics | head -1
  [ -n "${DEVELOPER_DIR:-}" ] && echo "DEVELOPER_DIR=$DEVELOPER_DIR" || echo "DEVELOPER_DIR unset (CommandLineTools)"
}

do_app() {
  if [ "$cmd" = app ]; then
    [ -d "$SRC/.git" ] && [ "$(cat "$PREPARED" 2>/dev/null)" = "$(git -C "$SRC" rev-parse HEAD)" ] || die "run build first"
    require_mainline
  fi
  cd "$SRC"
  read_versions
  xcode_ready || die "Xcode is not ready (DEVELOPER_DIR=${DEVELOPER_DIR:-unset}); see: build_local.sh xcode"
  export MACOSX_DEPLOYMENT_TARGET=$MIN_MACOS_VERSION
  show_versions
  "$DEVELOPER_DIR/usr/bin/xcodebuild" -version

  pods_min_target
  build_lan

  local out="$ZB/out" build
  if [ "$ZB_FLAVOR" = client ]; then
    build="$ZB_BUILD"
    stamp_version "$build"   # `app` may finish a checkout prepared for another number
    out="$out/client-$build"
    mkdir -p "$out"
  fi

  log "Build $APP_NAME"
  if [ "$cmd" = check ]; then
    export FLUTTER_XCODE_CODE_SIGNING_ALLOWED=NO FLUTTER_XCODE_CODE_SIGNING_REQUIRED=NO
  fi
  ./build.py $BUILD_FLAGS

  log "Assert macOS bundle"
  local pb=/usr/libexec/PlistBuddy plist="$APP_PATH/Contents/Info.plist"
  test -d "$APP_PATH"
  test "$($pb -c 'Print :CFBundleName' "$plist")" = "$APP_NAME"
  test "$($pb -c 'Print :CFBundleExecutable' "$plist")" = "$APP_NAME"
  test "$($pb -c 'Print :CFBundleIdentifier' "$plist")" = "top.fancr.$SCHEME"
  log "Bundle Zhidie LAN helpers"
  local lan helper
  lan=$(lan_cache)
  mkdir -p "$APP_PATH/Contents/Helpers" "$APP_PATH/Contents/Resources"
  install -m 755 "$lan/$LAN_DAEMON" "$lan/$LAN_CLI" "$APP_PATH/Contents/Helpers/"
  install -m 644 "$lan/LICENSE-tailscale.txt" "$APP_PATH/Contents/Resources/"
  for helper in "$LAN_DAEMON" "$LAN_CLI"; do
    test -x "$APP_PATH/Contents/Helpers/$helper"
    test "$(lipo -archs "$APP_PATH/Contents/Helpers/$helper")" = arm64
  done
  if [ "$ZB_FLAVOR" = client ]; then
    test "$($pb -c 'Print :CFBundleURLTypes:0:CFBundleURLName' "$plist")" = "top.fancr.$SCHEME"
    test "$($pb -c 'Print :CFBundleURLTypes:0:CFBundleURLSchemes:0' "$plist")" = "$SCHEME"
    if "$pb" -c 'Print :ZhidieBuild' "$plist" >/dev/null 2>&1; then
      "$pb" -c 'Delete :ZhidieBuild' "$plist"
    fi
    "$pb" -c "Add :ZhidieBuild integer $build" "$plist"
    test "$($pb -c 'Print :ZhidieBuild' "$plist")" = "$build"
    LC_ALL=C strings -a "$APP_PATH/Contents/Frameworks/liblibrustdesk.dylib" |
      grep -F "ZHIDIE_BUILD=$build;" >/dev/null || die "Rust build number differs from Info.plist"
    # Finder, the Dock and the menu bar show 知迭云电脑; the bundle keeps its ASCII file name, which
    # the updater and the LAN service rely on. Finder only localizes a name that equals the file name.
    local key lang strings
    for key in CFBundleDisplayName LSHasLocalizedDisplayName; do
      "$pb" -c "Delete :$key" "$plist" >/dev/null 2>&1 || true
    done
    "$pb" -c "Add :CFBundleDisplayName string $APP_NAME" -c "Add :LSHasLocalizedDisplayName bool true" "$plist"
    for lang in en zh-Hans zh-Hant; do
      strings="$APP_PATH/Contents/Resources/$lang.lproj/InfoPlist.strings"
      mkdir -p "${strings%/*}"
      printf 'CFBundleDisplayName = "知迭云电脑";\nCFBundleName = "知迭云电脑";\n' > "$strings"
      test "$(plutil -extract CFBundleDisplayName raw -o - "$strings")" = "知迭云电脑"
    done
  fi
  test -x "$APP_PATH/Contents/MacOS/$APP_NAME"
  test -x "$APP_PATH/Contents/MacOS/service"

  log "Rust tests (zhidie)"
  local features; features="$(./build.py $BUILD_FLAGS --print-features 2>/dev/null | tail -1)"
  cargo test --locked --release --lib --features "$features" zhidie

  local version dmg
  version=$(grep -m1 '^version' Cargo.toml | sed -E 's/.*"(.*)".*/\1/'); test -n "$version"
  if [ "$ZB_FLAVOR" = host ]; then
    "$pb" -c 'Delete :ZhidieBuild' "$plist" 2>/dev/null || true
    "$pb" -c "Add :ZhidieBuild string $ZB_BUILD" "$plist"
    "$pb" -c "Set :CFBundleShortVersionString $version" "$plist"
    "$pb" -c "Set :CFBundleVersion $ZB_BUILD" "$plist"
  fi
  if [ "$cmd" = check ]; then
    log "Checked $APP_NAME (build $ZB_BUILD)"
    return 0
  fi
  sign_app

  log "Create dmg"
  dmg="${APP_NAME}-${version}-${ARCH}.dmg"
  if [ "$ZB_FLAVOR" = host ]; then
    dmg="${APP_NAME}-${version}-${ARCH}-b${ZB_BUILD}.dmg"
  fi
  rm -f "$dmg"
  local skip=""
  # Over SSH Finder cannot be scripted to lay out the window; the dmg is the same otherwise.
  [ -n "${SSH_CONNECTION:-}" ] && skip="--skip-jenkins"
  create-dmg $skip --icon "$APP_NAME.app" 200 190 --hide-extension "$APP_NAME.app" --window-size 800 400 \
    --app-drop-link 600 185 "$dmg" "$APP_PATH"
  test -f "$dmg"
  cp -f "$dmg" "$out/$dmg"
  log "done: $out/$dmg ($(git rev-parse --short HEAD))"
  shasum -a 256 "$out/$dmg"
}

SIGN_DIR="${ZB_SIGN_DIR:-$ZB/signing}"
case "$SIGN_DIR" in /*) ;; *) SIGN_DIR="$PWD/$SIGN_DIR" ;; esac
SIGN_KC="$SIGN_DIR/zhidie-sign.keychain-db"

# The certificate is self-signed and not trusted by macOS: codesign accepts it anyway, and the
# designated requirement becomes `identifier ... and certificate leaf = H"<sha1>"`, which is what
# macOS checks Screen Recording / Accessibility grants against. Same certificate, same requirement.
do_signing_cert() {
  [ ! -e "$SIGN_DIR" ] || die "$SIGN_DIR already exists; reuse it (a new certificate makes every Mac grant the permissions again)"
  mkdir -p "$SIGN_DIR"; chmod 700 "$SIGN_DIR"
  local pass tmp; pass=$(openssl rand -hex 24); tmp=$(mktemp -d)
  trap 'rm -rf "$tmp"' EXIT
  ( umask 077; printf '%s' "$pass" > "$SIGN_DIR/pass" )
  openssl req -x509 -newkey rsa:3072 -nodes -keyout "$tmp/key.pem" -out "$SIGN_DIR/cert.pem" -days 9125     -subj "/CN=Zhidie Host Code Signing" -addext "basicConstraints=critical,CA:false"     -addext "keyUsage=critical,digitalSignature" -addext "extendedKeyUsage=critical,codeSigning"
  ( umask 077; openssl pkcs12 -export -inkey "$tmp/key.pem" -in "$SIGN_DIR/cert.pem"       -name "Zhidie Host Code Signing" -out "$SIGN_DIR/zhidie-sign.p12" -passout "file:$SIGN_DIR/pass" )
  rm -rf "$tmp"
  security create-keychain -p "$pass" "$SIGN_KC"
  security set-keychain-settings "$SIGN_KC"
  security unlock-keychain -p "$pass" "$SIGN_KC"
  security import "$SIGN_DIR/zhidie-sign.p12" -k "$SIGN_KC" -P "$pass" -T /usr/bin/codesign >/dev/null
  security set-key-partition-list -S apple-tool:,apple:,codesign: -s -k "$pass" "$SIGN_KC" >/dev/null
  log "signing certificate $(sign_hash) in $SIGN_DIR"
  echo "Back up the whole $SIGN_DIR folder now (losing it means every Mac grants the permissions again)."
  echo "To restore elsewhere, copy the folder back; the keychain is in it."
}

sign_hash() { openssl x509 -in "$SIGN_DIR/cert.pem" -noout -fingerprint -sha1 | sed 's/.*=//; s/://g'; }

sign_app() {
  local helper
  if [ ! -f "$SIGN_KC" ]; then
    [ "${ZB_ADHOC:-0}" = 1 ] || die "no signing certificate in $SIGN_DIR (restore the backup, or run: build_local.sh signing-cert; ZB_ADHOC=1 to sign ad-hoc)"
    log "Ad-hoc sign (ZB_ADHOC=1: macOS will ask for the permissions again after this update)"
    for helper in "$LAN_DAEMON" "$LAN_CLI"; do
      codesign --force -s - "$APP_PATH/Contents/Helpers/$helper"
    done
    codesign --force --deep -s - "$APP_PATH"
    codesign --verify --deep --strict "$APP_PATH"
    return
  fi
  local hash req; hash=$(sign_hash)
  log "Sign with certificate $hash"
  security unlock-keychain -p "$(cat "$SIGN_DIR/pass")" "$SIGN_KC"
  if [ "$ZB_FLAVOR" = client ]; then
    local item
    for helper in "$LAN_DAEMON" "$LAN_CLI"; do
      codesign --force --keychain "$SIGN_KC" -s "$hash" --identifier "$helper" "$APP_PATH/Contents/Helpers/$helper"
    done
    # Sign nested code inside out. Retain the release identity of the existing service.
    while IFS= read -r -d '' item; do
      codesign --force --keychain "$SIGN_KC" -s "$hash" "$item"
    done < <(find "$APP_PATH/Contents/Frameworks" -depth \( -name '*.framework' -type d -o -name '*.dylib' -type f \) -print0)
    codesign --force --keychain "$SIGN_KC" -s "$hash" --identifier service "$APP_PATH/Contents/MacOS/service"
    codesign --force --keychain "$SIGN_KC" -s "$hash" "$APP_PATH"
    for helper in "$LAN_DAEMON" "$LAN_CLI"; do
      codesign -v -R="identifier \"$helper\" and certificate leaf = H\"$hash\"" "$APP_PATH/Contents/Helpers/$helper"
    done
  else
    for helper in "$LAN_DAEMON" "$LAN_CLI"; do
      codesign --force --keychain "$SIGN_KC" -s "$hash" "$APP_PATH/Contents/Helpers/$helper"
    done
    codesign --force --deep --keychain "$SIGN_KC" -s "$hash" "$APP_PATH"
  fi
  codesign --verify --deep --strict "$APP_PATH"
  req=$(codesign -d -r- "$APP_PATH" 2>&1 | grep '^designated =>')
  echo "$req"
  printf '%s' "$req" | grep -qi "certificate leaf = H\"$hash\"" || die "designated requirement is not tied to the signing certificate"
  local bin
  for bin in "$APP_PATH/Contents/MacOS/$APP_NAME" "$APP_PATH/Contents/MacOS/service" \
             "$APP_PATH/Contents/Helpers/$LAN_DAEMON" "$APP_PATH/Contents/Helpers/$LAN_CLI"; do
    codesign -d -r- "$bin" 2>&1 | grep -qi "certificate leaf = H\"$hash\"" || die "$bin is not signed with the certificate"
  done
}

do_xcode() { # path to Xcode*.xip
  [ $# -eq 1 ] && [ -s "$1" ] || die "usage: build_local.sh xcode <Xcode.xip>"
  local xip; xip="$(cd "$(dirname "$1")" && pwd)/$(basename "$1")"
  if [ ! -d "$ZB/Xcode.app" ]; then
    log "unpacking $xip (takes a while)"
    rm -rf "$ZB/xcode-unpack"; mkdir -p "$ZB/xcode-unpack"
    (cd "$ZB/xcode-unpack" && xip --expand "$xip")
    local app; app="$(ls -d "$ZB/xcode-unpack"/Xcode*.app | head -1)"
    [ -d "$app" ] || die "no Xcode*.app in the archive"
    mv "$app" "$ZB/Xcode.app"; rm -rf "$ZB/xcode-unpack"
  fi
  local x="$ZB/Xcode.app/Contents/Developer/usr/bin/xcodebuild"
  "$x" -version || true
  cat <<EOF

An admin must run these once on this Mac (Terminal, asks for the login password):
  sudo "$x" -license accept
  sudo "$x" -runFirstLaunch
Then: build_local.sh app   (or build_local.sh build <commit> <bridge.tgz>)
EOF
}

# The repository tests source the same gate without setting up a build environment.
if [[ "${BASH_SOURCE[0]}" != "$0" ]]; then return 0; fi

cmd="${1:-}"; [ $# -gt 0 ] && shift
case "$cmd" in
  env) attach_image; zb_env; for v in ZB RUSTUP_HOME CARGO_HOME GEM_HOME GEM_PATH CP_HOME_DIR PUB_CACHE VCPKG_ROOT \
         VCPKG_DOWNLOADS VCPKG_DEFAULT_BINARY_CACHE PATH LIBCLANG_PATH DEVELOPER_DIR https_proxy; do
         [ -n "${!v:-}" ] && printf 'export %s=%q\n' "$v" "${!v}"; done; exit 0 ;;
  setup|build|check|app|xcode|signing-cert) ;;
  *) sed -n '2,32p' "$0"; exit 2 ;;
esac
case "$cmd" in build|check|app) require_build ;; esac
if [ "$ZB_FLAVOR" = client ] && { [ "$cmd" = build ] || [ "$cmd" = app ]; }; then
  [ "${ZB_ADHOC:-0}" != 1 ] || die "client builds require the signing certificate (no ZB_ADHOC=1)"
fi
attach_image
zb_env
case "$cmd" in build|check|app) build_lock ;; esac
LOG="$ZB/logs/$cmd-$(date +%Y%m%d-%H%M%S).log"
exec > >(tee -a "$LOG") 2>&1
echo "log: $LOG"
case "$cmd" in
  setup) do_setup ;;
  build|check) do_build "$@" ;;
  app) do_app ;;
  xcode) do_xcode "$@" ;;
  signing-cert) do_signing_cert ;;
esac
