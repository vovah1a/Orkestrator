#!/usr/bin/env bash
# Run from the repository root on an x86_64 host with writable /dev/kvm.
set -euo pipefail
work=$(mktemp -d)
trap 'rm -rf -- "$work"' EXIT

images=https://deb.debian.org/debian/dists/bookworm/main/installer-amd64/current/images
kernel=netboot/debian-installer/amd64/linux
curl -fsSL --retry 3 "$images/SHA256SUMS" -o "$work/SHA256SUMS"
curl -fsSL --retry 3 "$images/$kernel" -o "$work/linux"
(cd "$work" && awk -v path="./$kernel" '$2 == path {print $1, " linux"}' SHA256SUMS | sha256sum --check --strict)

cargo test --manifest-path src-tauri/Cargo.toml --locked --all-features \
  --test scheduler --no-run --message-format=json > "$work/build.jsonl"
scheduler=$(jq -ers '[.[] | select(.reason == "compiler-artifact" and .target.name == "scheduler"
  and .target.kind == ["test"]) | .executable] | select(length == 1) | .[0]' "$work/build.jsonl")
profile=$(dirname "$(dirname "$scheduler")")

# Package only the test, its children and their runtime dependencies. Cargo
# embeds absolute paths to both binaries in the integration test.
archive=$work/initramfs
guest=$archive/guest
mkdir -p "$archive/bin" "$archive/newroot" "$guest"/{dev,proc,sys,run,tmp,home/test,usr/bin,usr/lib64}
ln -s usr/bin "$guest/bin"
ln -s usr/lib "$guest/lib"
ln -s usr/lib64 "$guest/lib64"
ln -s /usr/bin/dash "$guest/usr/bin/sh"
install /usr/bin/busybox "$archive/bin/busybox"
install /usr/bin/busybox "$guest/usr/bin/busybox"
install scripts/linux61/init.sh "$archive/init"
install scripts/linux61/init.sh "$guest/init"
install "$scheduler" "$guest/runner"
programs=("$profile/orkestrator" "$profile/fixture_cli" /usr/bin/{bwrap,flock,setpriv,dash,true})
for program in "${programs[@]}"; do
  install -D "$program" "$guest$program"
done
ldd "$scheduler" "${programs[@]}" > "$work/ldd"
if grep -F 'not found' "$work/ldd"; then exit 1; fi
awk '$2 == "=>" && $3 ~ /^\// {print $3} $1 ~ /^\// && $2 ~ /^\(/ {print $1}' "$work/ldd" |
  sort -u | while read -r library; do install -D "$library" "$guest$library"; done

(cd "$archive" && find . -print0 | cpio --null -o -H newc --owner=0:0 | gzip -1 > "$work/initrd.gz")
timeout 180 qemu-system-x86_64 -accel kvm -cpu host -smp 2 -m 1536 \
  -nodefaults -no-user-config -nic none -display none -serial stdio -monitor none -no-reboot \
  -kernel "$work/linux" -initrd "$work/initrd.gz" \
  -append 'console=ttyS0 rdinit=/init loglevel=3 panic=1' | tee "$work/console"
python3 scripts/linux61/check_trace.py "$work/console"
