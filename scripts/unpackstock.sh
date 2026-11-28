#!/usr/bin/env bash
# Unpacks what of Rabbit's release the image readers' ignored tests are held to, with Android's and e2fsprogs' own tools rather than ours: the boot image's ramdisk, its cpio, and the vendor partition's firmware. On macOS it runs in the Lima VM that setupcodebase.sh makes.
set -euo pipefail
cd "$(dirname "$0")/.."

if [[ $(uname -s) == Darwin ]]; then
    exec limactl shell --start --workdir "$(pwd -P)" r1metal scripts/unpackstock.sh
fi

RELEASE=stock/v0.8.293/rabbit_OS_v0.8.293_20250516110545
OUT=stock/v0.8.293/unpacked
WORK=$(mktemp -d)
trap 'rm -rf "$WORK"' EXIT

missing=()
for tool in unpack_bootimg simg2img lz4 debugfs python3; do
    command -v "$tool" > /dev/null || missing+=("$tool")
done
if (( ${#missing[@]} )); then
    echo "missing: ${missing[*]} (on Debian: sudo apt install mkbootimg android-sdk-libsparse-utils lz4 e2fsprogs python3)" >&2
    exit 1
fi

rm -rf "$OUT"
mkdir -p "$OUT/boot" "$OUT/vendor"
unpack_bootimg --boot_img "$RELEASE/boot.img" --out "$WORK/boot" > /dev/null
cp "$WORK/boot/ramdisk" "$OUT/boot/ramdisk"
lz4 -dc "$OUT/boot/ramdisk" > "$OUT/ramdisk.cpio"

# Debian has no reader of the super partition's table, so the vendor partition is found by its ext4 superblock and volume name.
simg2img "$RELEASE/super.img" "$WORK/super.raw"
python3 -I - "$WORK/super.raw" > "$WORK/found" <<'PY'
import struct, sys
image = open(sys.argv[1], 'rb')
image.seek(0, 2)
size = image.tell()
for start in range(0, size, 4096):
    image.seek(start + 1024)
    block = image.read(1024)
    if len(block) < 1024 or block[56:58] != b'\x53\xef':
        continue
    blocks, = struct.unpack_from('<I', block, 4)
    first, = struct.unpack_from('<I', block, 20)
    log, = struct.unpack_from('<I', block, 24)
    if log > 6 or first != (1 if log == 0 else 0) or blocks == 0 or start + (blocks << (10 + log)) > size:
        continue
    print(start, blocks << (10 + log), block[120:136].split(b'\0')[0].decode('latin-1') or '-')
PY
read -r start length _ < <(awk '$3 == "vendor"' "$WORK/found")
dd if="$WORK/super.raw" of="$WORK/vendor.img" bs=4096 skip=$((start / 4096)) count=$((length / 4096)) status=none
debugfs -R "rdump /firmware $OUT/vendor" "$WORK/vendor.img" 2> /dev/null
echo "unpacked into $OUT: boot/ramdisk, ramdisk.cpio and $(ls "$OUT/vendor/firmware" | wc -l) files of vendor/firmware"
