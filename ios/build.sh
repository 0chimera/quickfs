#!/bin/sh
# Builds out/QuickFS-iphone.ipa, unsigned. It has to be signed before an iPhone
# takes it. Needs a Mac with Xcode and Rust.
set -e
cd "$(dirname "$0")/.."
rustup target add aarch64-apple-ios
version=$(sed -n 's/^version = "\(.*\)"/\1/p' Cargo.toml | head -1)
build=target/ios
xcodebuild -quiet -project ios/QuickFS.xcodeproj -scheme QuickFS -configuration Release \
  -destination generic/platform=iOS -derivedDataPath $build MARKETING_VERSION="$version" \
  CODE_SIGNING_ALLOWED=NO build

rm -rf $build/ipa out/QuickFS-iphone.ipa
mkdir -p $build/ipa/Payload out
cp -R $build/Build/Products/Release-iphoneos/QuickFS.app $build/ipa/Payload/
(cd $build/ipa && zip -qry9 ../QuickFS-iphone.ipa Payload)
mv $build/QuickFS-iphone.ipa out/
ls -l out/QuickFS-iphone.ipa
