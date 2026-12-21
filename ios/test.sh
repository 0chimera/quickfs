#!/bin/bash
# Runs the app in an iPhone simulator, and lets it exchange files with this Mac.
# Screenshots end up in out/shots. Needs Xcode and Rust.
set -euo pipefail
cd "$(dirname "$0")/.."
rustup target add aarch64-apple-ios-sim
export WORK; WORK=$(mktemp -d)
mkdir -p "$WORK"/{tasks,shots,received}

CARGO_PROFILE_RELEASE_LTO=false CARGO_PROFILE_RELEASE_CODEGEN_UNITS=16 \
  cargo build --release --locked --no-default-features --bin quickfs
cp target/release/quickfs "$WORK/program"

quickfs() { QUICKFS_CONFIG="$WORK/macbook" "$WORK/program" "$@"; }
server() { QUICKFS_CONFIG="$WORK/server" "$WORK/program" "$@"; }
start_mac() { quickfs receive </dev/null >"$WORK/macbook.log" 2>&1 & }
start_server() { server receive </dev/null >"$WORK/server.log" 2>&1 & }
start_others() {
  for i in {1..9}; do
    export QUICKFS_CONFIG="$WORK/other$i"
    "$WORK/program" set name "Device $i"
    "$WORK/program" set port "4784$i"
    "$WORK/program" set internet off
    "$WORK/program" receive </dev/null >"$WORK/others.log" 2>&1 &
  done
}
export -f quickfs server start_mac start_server start_others
server register "$(quickfs id)"
quickfs set name MacBook
quickfs set port 47831
quickfs set folder "$WORK/received"
quickfs set server 127.0.0.1:47832
server set name Server
server set port 47832
server set folder "$WORK/received"
server set role server

cp assets/icon-256.png "$WORK/picture.png"
head -c 1500000000 /dev/zero >"$WORK/big.bin"
head -c 50000 /dev/urandom >"$WORK/sample.dat"
echo "This was sent while the app was closed." >"$WORK/later.txt"

# Does what the test asks for.
(
  cd "$WORK"
  while [ -d tasks ]; do
    for task in tasks/*.sh; do
      [ -e "$task" ] || continue
      name=${task%.sh}
      mv "$task" "$name.running"
      (bash "$name.running" >"$name.out" 2>&1 </dev/null; mv "$name.out" "$name.done") &
    done
    sleep 0.1
  done
) &
finish() {
  mkdir -p out && rm -rf out/shots && cp -R "$WORK/shots" out/shots
  tail -n 50 "$WORK"/*.log "$WORK"/tasks/* 2>/dev/null >out/shots/mac.txt || true
  pkill -f "$WORK/program" || true
  rm -rf "$WORK"
}
trap finish EXIT

device=${DEVICE:-iPhone 17}
TEST_RUNNER_WORK="$WORK" xcodebuild test -project ios/QuickFS.xcodeproj -scheme QuickFS \
  -destination "platform=iOS Simulator,name=$device" -derivedDataPath target/ios-test \
  -parallel-testing-enabled NO -collect-test-diagnostics never 2>&1 |
  grep -vE '^    (cd|export|/Applications|builtin|setenv) ' | tail -n "${LINES_SHOWN:-150}"
