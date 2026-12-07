#!/bin/sh
# Rebuilds NVIDIA-Linux-x86_64-999.1.2.run: a few KiB shaped like NVIDIA's
# makeself installer (a shell header, then a zstd compressed tar that opens
# with its folder entry ./ and names the rest without a leading ./), holding
# ELF stubs instead of NVIDIA's libraries. The
# tests of src/hardware/makeself.rs read it; it holds no NVIDIA code.
#
# Usage: tests/fixtures/nvidia/make.sh        (needs sh, tar and zstd)
set -eu

version=999.1.2
name=NVIDIA-Linux-x86_64-$version
here=$(cd -- "$(dirname -- "$0")" && pwd)
work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT
cd "$work"

# An ELF64 little-endian shared object header for x86-64 (e_type 3,
# e_machine 62), padded with filler bytes to $2 bytes.
elf() {
    {
        printf '\177ELF\002\001\001\000\000\000\000\000\000\000\000\000\003\000\076\000'
        head -c "$(($2 - 20))" /dev/zero | tr '\000' 'x'
    } >"$1"
}

mkdir firmware
printf 'firmware stub' >firmware/gsp_ga10x.bin
elf "libnvidia-encode.so.$version" 2048
elf "libnvcuvid.so.$version" 3072
elf "libcuda.so.$version" 4096
elf "libnvidia-ptxjitcompiler.so.$version" 1024
elf "libGLX_nvidia.so.$version" 512
ln -s "libnvidia-encode.so.$version" libnvidia-encode.so.1

tar --owner=0 --group=0 --numeric-owner --mtime=@0 --no-recursion -cf payload.tar \
    ./ firmware firmware/gsp_ga10x.bin \
    "libnvidia-encode.so.$version" libnvidia-encode.so.1 \
    "libnvcuvid.so.$version" "libGLX_nvidia.so.$version" \
    "libcuda.so.$version" "libnvidia-ptxjitcompiler.so.$version"
zstd -q -19 payload.tar -o payload.tar.zst

{
    printf '#!/bin/sh\n'
    printf '# This script was generated using Makeself (a test stand-in)\n'
    printf 'label="NVIDIA Accelerated Graphics Driver for Linux-x86_64 %s"\n' "$version"
    printf 'script="./nvidia-installer"\n'
    printf 'targetdir="%s-no-compat32"\n' "$name"
    printf 'skip=20\n'
    n=6
    while [ "$n" -lt 18 ]; do
        printf 'echo "this line is shell text that never runs"\n'
        n=$((n + 1))
    done
    printf 'exit 0\n'
    cat payload.tar.zst
} >"$here/$name.run"
ls -l "$here/$name.run"
