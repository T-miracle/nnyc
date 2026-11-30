#!/usr/bin/env bash
# Build only the DeskStream H.264 runtime with an x86_64 Windows cross compiler.
set -euo pipefail
cache=$(realpath "$1")
out=$(realpath -m "$2")
work=${DESK_CODEC_WORK:-$(mktemp -d)}
echo "Building codec SDK in $work"
cd "$work"
for name in toolchain cmake ffmpeg nv vpl openh264; do
    test ! -d "$name" || continue
    mkdir "$name"
    tar -xf "$(find "$cache" -maxdepth 1 -name "$name.tar.*" -print -quit)" --strip-components=1 -C "$name"
done
dpkg-deb -x "$cache/nasm.deb" nasm
export PATH="$work/toolchain/bin:$work/cmake/bin:$work/nasm/usr/bin:$PATH"
cross=x86_64-w64-mingw32
prefix="$work/sdk"
mkdir -p "$prefix/include/AMF" "$prefix/lib/pkgconfig"
cp -R "$cache/amf-headers/amf/public/include/." "$prefix/include/AMF/"
make -C nv PREFIX="$prefix" install
cmake -S vpl -B vpl-build -DCMAKE_SYSTEM_NAME=Windows -DCMAKE_C_COMPILER=$cross-clang -DCMAKE_CXX_COMPILER=$cross-clang++ -DCMAKE_RC_COMPILER=$cross-windres -DCMAKE_CXX_FLAGS="-include windows.h" -DCMAKE_BUILD_TYPE=Release -DCMAKE_INSTALL_PREFIX="$prefix" -DBUILD_TOOLS=OFF -DBUILD_EXAMPLES=OFF -DBUILD_TESTS=OFF
cmake --build vpl-build --parallel 8
cmake --install vpl-build
make -C openh264 -j8 OS=mingw_nt ARCH=x86_64 CC=$cross-clang CXX=$cross-clang++ AR=$cross-ar ASM=nasm libraries
make -C openh264 OS=mingw_nt ARCH=x86_64 CC=$cross-clang CXX=$cross-clang++ AR=$cross-ar ASM=nasm PREFIX="$prefix" install-shared
export PKG_CONFIG_LIBDIR="$prefix/lib/pkgconfig:$prefix/lib64/pkgconfig"
cd ffmpeg
./configure --prefix="$prefix" --enable-cross-compile --target-os=mingw32 --arch=x86_64 --cc=$cross-clang --cxx=$cross-clang++ --ar=$cross-ar --ranlib=$cross-ranlib --windres=$cross-windres --strip=$cross-strip --pkg-config=pkg-config --disable-static --enable-shared --disable-everything --disable-autodetect --disable-programs --disable-doc --disable-debug --disable-avdevice --disable-avformat --disable-avfilter --disable-swresample --enable-d3d11va --enable-ffnvcodec --enable-nvenc --enable-amf --enable-libvpl --enable-libopenh264 --enable-decoder=h264 --enable-hwaccel=h264_d3d11va,h264_d3d11va2 --enable-encoder=h264_nvenc,h264_amf,h264_qsv,libopenh264 --extra-cflags="-I$prefix/include" --extra-ldflags="-L$prefix/lib"
for item in H264_NVENC_ENCODER H264_AMF_ENCODER H264_QSV_ENCODER LIBOPENH264_ENCODER H264_D3D11VA2_HWACCEL; do
    grep -q "^#define CONFIG_$item 1" config_components.h
done
make -j12
for lib in avutil avcodec swscale; do
    def=$(find "lib$lib" -name "$lib-*.def" -print -quit)
    "$cross-dlltool" -d "$def" -D "$(basename "$def" .def).dll" -l "lib$lib/$lib.lib"
done
make install
mkdir -p "$out"/{bin,include,lib,licenses}
cp -r "$prefix/include/." "$out/include/"
cp -r "$prefix/lib/." "$out/lib/"
cp libavcodec/avcodec.lib libavutil/avutil.lib libswscale/swscale.lib "$out/lib/"
find "$prefix" -iname '*.dll' -exec cp {} "$out/bin/" \;
for dll in libc++.dll libunwind.dll; do
    cp "$work/toolchain/$cross/bin/$dll" "$out/bin/"
done
cp COPYING.LGPLv2.1 "$out/licenses/FFmpeg-LGPL-2.1.txt"
cp ../openh264/LICENSE "$out/licenses/OpenH264-BSD.txt"
cp ../vpl/LICENSE "$out/licenses/oneVPL-MIT.txt"
cp ../nv/include/ffnvcodec/nvEncodeAPI.h "$out/licenses/nv-codec-headers.txt"
cp "$work/toolchain/LICENSE.TXT" "$out/licenses/LLVM-runtime.txt"
find "$cache/amf-headers" -iname 'license*' -exec cp {} "$out/licenses/AMF-license.txt" \;
printf '%s\n' "$work" > "$out/build-directory.txt"
