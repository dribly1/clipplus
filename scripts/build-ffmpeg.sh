#!/bin/bash
# Builds the minimal static FFmpeg that Clip+ links (hardware encoders, AAC and MP4 only).
# Needs: mingw-w64, nasm, git, make. Installs into $CLIPPLUS_FFMPEG (default ~/w64).
set -e
P=${CLIPPLUS_FFMPEG:-$HOME/w64}; W=$(mktemp -d); cd "$W"
git clone -q --depth 1 -b n8.1.4 https://github.com/FFmpeg/FFmpeg ffmpeg
git clone -q --depth 1 -b n12.1.14.0 https://github.com/FFmpeg/nv-codec-headers nvh
git clone -q --depth 1 -b v1.5.0 https://github.com/GPUOpen-LibrariesAndSDKs/AMF amf
make -s -C nvh install PREFIX="$P"
mkdir -p "$P/include/AMF" && cp -r amf/amf/public/include/* "$P/include/AMF/"
mkdir build && cd build
PKG_CONFIG_PATH=$P/lib/pkgconfig PKG_CONFIG_LIBDIR=$P/lib/pkgconfig ../ffmpeg/configure --prefix=$P --arch=x86_64 --target-os=mingw32 --cross-prefix=x86_64-w64-mingw32- --enable-cross-compile --pkg-config=pkg-config \
 --extra-cflags="-I$P/include" --disable-everything --disable-autodetect --disable-programs --disable-doc --disable-avdevice --disable-avfilter --disable-swscale --disable-network --enable-static --disable-shared --enable-w32threads --disable-debug \
 --enable-d3d11va --enable-ffnvcodec --enable-nvenc --enable-amf --enable-mediafoundation \
 --enable-encoder=h264_nvenc,hevc_nvenc,av1_nvenc,h264_amf,hevc_amf,av1_amf,h264_mf,hevc_mf,aac,mpeg4 --enable-muxer=mp4 --enable-protocol=file --enable-bsf=extract_extradata,hevc_metadata,h264_metadata,av1_metadata --enable-parser=h264,hevc,av1
make -j"$(nproc)" && make install
