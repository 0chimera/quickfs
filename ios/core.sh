#!/bin/sh
# Builds the part of the app that is written in Rust. Xcode runs this.
set -e
case "$PLATFORM_NAME" in
  iphoneos) target=aarch64-apple-ios ;;
  iphonesimulator) target=aarch64-apple-ios-sim ;;
  *) echo "error: QuickFS for iPhones can't be built for $PLATFORM_NAME"; exit 1 ;;
esac
# Making it small takes long, and only matters in the end.
if [ "$CONFIGURATION" = Debug ]; then
  quick="CARGO_PROFILE_RELEASE_LTO=false CARGO_PROFILE_RELEASE_CODEGEN_UNITS=16"
fi
cd "$SRCROOT/.."
# Some of it runs on this Mac, where Xcode's settings for iPhones only disturb.
env -i HOME="$HOME" PATH="$HOME/.cargo/bin:/usr/bin:/bin:$PATH:/opt/homebrew/bin" \
  IPHONEOS_DEPLOYMENT_TARGET="$IPHONEOS_DEPLOYMENT_TARGET" $quick \
  cargo build --release --locked -p quickfs-ios --target $target
cp "target/$target/release/libquickfs_ios.a" "$BUILT_PRODUCTS_DIR/"
