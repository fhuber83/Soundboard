#!/usr/bin/env bash
# Builds a trimmed, static, LGPL FFmpeg for Linux release builds.
#
#   scripts/build-ffmpeg.sh [prefix]      (default: app/ffmpeg-static)
#
# Then build with
#
#   PKG_CONFIG_PATH=<prefix>/lib/pkgconfig cargo build --release --manifest-path app/Cargo.toml --features static-ffmpeg
#
# Only what the soundboard plays is included: common containers and codecs,
# with hardware decoding through VAAPI, NVDEC (CUDA) and Vulkan. AV1 also
# gets dav1d (BSD), since FFmpeg's own AV1 decoder only works on the GPU.
# The result links only libva and zlib dynamically (libcuda and libvulkan are
# loaded at runtime if present), so one binary runs on any recent distro.
#
# Needs: git, make, a C compiler, nasm, meson, ninja, pkg-config, libva-dev,
# zlib1g-dev.
set -euo pipefail

FFMPEG_VERSION=n9.1
# 11.1 headers: decoding works with NVIDIA drivers from 470 on.
NV_HEADERS_VERSION=n11.1.5.3
VULKAN_HEADERS_VERSION=v1.4.369
DAV1D_VERSION=1.5.5

root=$(cd "$(dirname "$0")/.." && pwd)
prefix=$(realpath -m -s "${1:-$root/app/ffmpeg-static}")
work=${FFMPEG_BUILD_DIR:-$root/app/target/ffmpeg-build}
stamp="$FFMPEG_VERSION $NV_HEADERS_VERSION $VULKAN_HEADERS_VERSION $DAV1D_VERSION $(sha256sum "$0" | cut -c1-16)"

if [[ -f $prefix/.stamp && $(cat "$prefix/.stamp") == "$stamp" ]]; then
  echo "FFmpeg already built in $prefix"
  exit 0
fi

# Only ever delete a prefix this script created.
if [[ -e $prefix && ! -f $prefix/.stamp ]] && [[ -n $(ls -A "$prefix") ]]; then
  echo "$prefix exists and was not created by this script; refusing to overwrite it" >&2
  exit 1
fi
rm -rf "$work" "$prefix"
mkdir -p "$work" "$prefix"
cd "$work"

fetch() { git -c advice.detachedHead=false clone -q --depth 1 -b "$2" "$1" "$3"; }
fetch https://github.com/FFmpeg/nv-codec-headers "$NV_HEADERS_VERSION" nv-codec-headers
fetch https://github.com/KhronosGroup/Vulkan-Headers "$VULKAN_HEADERS_VERSION" vulkan-headers
fetch https://code.videolan.org/videolan/dav1d.git "$DAV1D_VERSION" dav1d
fetch https://github.com/FFmpeg/FFmpeg "$FFMPEG_VERSION" ffmpeg

# Header-only dependencies go into a private prefix used only for building.
headers=$work/headers
make -C nv-codec-headers PREFIX="$headers" install >/dev/null
mkdir -p "$headers/include"
cp -r vulkan-headers/include/vk_video vulkan-headers/include/vulkan "$headers/include/"

# dav1d goes into the prefix itself: the final link needs libdav1d.a.
meson setup dav1d/build dav1d --prefix="$prefix" --libdir=lib \
  --buildtype=release --default-library=static \
  -Denable_tools=false -Denable_tests=false -Denable_examples=false >/dev/null
ninja -C dav1d/build install >/dev/null

demuxers=mov,matroska,avi,ogg,mpegts,mpegps,flv,mp3,aac,wav,flac
video=h264,hevc,vp8,vp9,av1,mpeg1video,mpeg2video,mpeg4,msmpeg4v3,h263,vc1,wmv3,theora,mjpeg,prores
audio=aac,aac_latm,mp3float,mp2float,opus,vorbis,flac,alac,ac3,eac3,pcm_s16le,pcm_s16be,pcm_s24le,pcm_s24be,pcm_s32le,pcm_s32be,pcm_f32le,pcm_f32be,pcm_u8,pcm_alaw,pcm_mulaw

cd ffmpeg
PKG_CONFIG_PATH="$headers/lib/pkgconfig:$prefix/lib/pkgconfig" ./configure \
  --prefix="$prefix" \
  --enable-static --disable-shared --enable-pic \
  --disable-programs --disable-doc --disable-debug \
  --disable-autodetect --disable-everything \
  --disable-avdevice --disable-avfilter --disable-network \
  --enable-protocol=file \
  --enable-demuxer="$demuxers" \
  --enable-decoder="$video,$audio,libdav1d" \
  --enable-libdav1d \
  --enable-parsers --enable-bsfs \
  --enable-zlib \
  --enable-vaapi \
  --enable-ffnvcodec --enable-nvdec \
  --enable-vulkan --extra-cflags="-I$headers/include" \
  --enable-hwaccels \
  --enable-pthreads

make -j"$(nproc)" >/dev/null
make install >/dev/null
echo "$stamp" >"$prefix/.stamp"

echo
echo "FFmpeg installed to $prefix"
echo "Hardware decoders: $(sed -n 's/^CONFIG_\([A-Z0-9_]*_\(VAAPI\|NVDEC\|VULKAN\)\)_HWACCEL=yes/\1/p' ffbuild/config.mak | tr 'A-Z\n' 'a-z ')"
