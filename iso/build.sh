#!/bin/bash
# Build the OpenClaw live/installer ISO (BIOS + UEFI hybrid, ISO9660 + Rock Ridge + Joliet).
#
#   sudo OPENCLAW_BIN=target/x86_64-unknown-linux-musl/release/openclaw iso/build.sh
#   sudo PROFILE=studio ... iso/build.sh   studio profile: the server plus a light desktop (Xfce),
#                                         low-latency audio (PipeWire) and the REAPER setup assistant
#
# Layout of the result:
#   /boot/grub/grub.cfg            GRUB menu (BIOS El Torito + EFI image from grub-mkrescue)
#   /casper/vmlinuz, /casper/initrd    kernel and casper initramfs
#   /casper/filesystem.squashfs    compressed root, mounted with an overlay in RAM
#   /casper/filesystem.manifest    installed package list
#   /repo                          local apt repository with the packages used to build the root
#   /sha256sums.txt                checksums of every file on the medium
set -euo pipefail
umask 022

here=$(cd "$(dirname "$0")" && pwd)
repo_root=$(cd "$here/.." && pwd)

# Ubuntu 26.04 LTS: OpenSSL 3.5, so the TLS fronts negotiate the hybrid post-quantum X25519MLKEM768.
SUITE=${SUITE:-resolute}
MIRROR=${MIRROR:-http://archive.ubuntu.com/ubuntu}
SECURITY_MIRROR=${SECURITY_MIRROR:-http://security.ubuntu.com/ubuntu}
ARCH=amd64
WITH_FIRMWARE=${WITH_FIRMWARE:-0}
PROFILE=${PROFILE:-server}
case "$PROFILE" in server|studio) ;; *) echo "PROFILE must be server or studio" >&2; exit 1 ;; esac
WORK=${WORK:-$repo_root/build/iso}
OPENCLAW_BIN=${OPENCLAW_BIN:-$repo_root/target/x86_64-unknown-linux-musl/release/openclaw}
VERSION=$("$OPENCLAW_BIN" --version | awk '{print $2}')
suffix=""
[ "$PROFILE" = studio ] && suffix=-studio
OUT=${OUT:-$repo_root/build/openclaw-$VERSION$suffix-$ARCH.iso}
export SOURCE_DATE_EPOCH=${SOURCE_DATE_EPOCH:-$(git -C "$repo_root" log -1 --format=%ct 2>/dev/null || date +%s)}

log() { printf '\n==> %s\n' "$*"; }
die() { echo "error: $*" >&2; exit 1; }

[ "$(id -u)" = 0 ] || die "run as root (debootstrap and chroot need it)"
for tool in debootstrap mksquashfs grub-mkrescue grub-mkfont xorriso dpkg-scanpackages mformat npm file; do
  command -v "$tool" >/dev/null || die "missing $tool: apt-get install debootstrap squashfs-tools grub-pc-bin grub-efi-amd64-bin grub-common xorriso mtools dpkg-dev npm file python3-pil fonts-dejavu-core"
done
python3 -c 'import PIL' 2>/dev/null || die "missing Pillow: apt-get install python3-pil fonts-dejavu-core"
file "$OPENCLAW_BIN" | grep -q 'static-pie linked\|statically linked' \
  || die "$OPENCLAW_BIN must be the static musl build (cargo build --release --target x86_64-unknown-linux-musl)"

# WORK is wiped below: refuse anything that is not a dedicated build directory.
WORK=$(realpath -m "$WORK")
case "$WORK" in
  /|/bin|/boot|/dev|/etc|/home|/lib*|/media|/mnt|/opt|/proc|/root|/run|/sbin|/srv|/sys|/tmp|/usr|/usr/*|/var|"$HOME")
    die "WORK=$WORK is a system directory; point it at a dedicated build directory" ;;
esac
if [ -e "$WORK" ] && [ -n "$(ls -A "$WORK" 2>/dev/null)" ] && [ ! -f "$WORK/.openclaw-iso-work" ]; then
  die "WORK=$WORK is not empty and was not created by this script; choose an empty directory"
fi
mkdir -p "$WORK"
touch "$WORK/.openclaw-iso-work"
rootfs=$WORK/rootfs
media=$WORK/media
mounted=()
cleanup() {
  for (( i=${#mounted[@]}-1; i>=0; i-- )); do umount -l "${mounted[$i]}" 2>/dev/null || true; done
}
trap cleanup EXIT
bind() { mount --bind "/$1" "$rootfs/$1"; mounted+=("$rootfs/$1"); }
# Clean environment inside the chroot; keep only proxy settings so package downloads work behind one.
in_root() {
  local keep=()
  for v in http_proxy https_proxy no_proxy HTTP_PROXY HTTPS_PROXY NO_PROXY; do
    [ -n "${!v:-}" ] && keep+=("$v=${!v}")
  done
  chroot "$rootfs" /usr/bin/env -i PATH=/usr/sbin:/usr/bin:/sbin:/bin DEBIAN_FRONTEND=noninteractive LANG=C.UTF-8 "${keep[@]}" "$@"
}

log "clean work directory $WORK"
rm -rf "$rootfs" "$media"
mkdir -p "$rootfs" "$media/casper" "$media/boot/grub" "$media/repo" "$media/.disk" "$(dirname "$OUT")"

log "debootstrap $SUITE from $MIRROR"
# A host debootstrap older than the suite has no script for it; every Ubuntu release since 7.10 uses gutsy's.
script=/usr/share/debootstrap/scripts/$SUITE
[ -e "$script" ] || script=/usr/share/debootstrap/scripts/gutsy
debootstrap --arch="$ARCH" --variant=minbase --components=main,restricted,universe \
  "$SUITE" "$rootfs" "$MIRROR" "$script"

bind dev; bind dev/pts; bind proc; bind sys

cat > "$rootfs/etc/apt/sources.list.d/ubuntu.sources" <<EOF
Types: deb
URIs: $MIRROR
Suites: $SUITE $SUITE-updates
Components: main restricted universe
Signed-By: /usr/share/keyrings/ubuntu-archive-keyring.gpg

Types: deb
URIs: $SECURITY_MIRROR
Suites: $SUITE-security
Components: main restricted universe
Signed-By: /usr/share/keyrings/ubuntu-archive-keyring.gpg
EOF
: > "$rootfs/etc/apt/sources.list"
# Never start services inside the build chroot.
printf '#!/bin/sh\nexit 101\n' > "$rootfs/usr/sbin/policy-rc.d"
chmod 755 "$rootfs/usr/sbin/policy-rc.d"

log "install packages"
in_root apt-get update -q
kernel=$(in_root apt-cache depends linux-image-generic | awk '/Depends: linux-image-[0-9]/{print $2; exit}')
[ -n "$kernel" ] || die "cannot resolve the generic kernel package"
# Drivers for real hardware: linux-modules-extra-* up to 24.04; from 26.04 they ship in linux-modules-*.
modules=${kernel/linux-image-/linux-modules-extra-}
in_root apt-cache show "$modules" >/dev/null 2>&1 || modules=${kernel/linux-image-/linux-modules-}
packages=(
  "$kernel" "$modules" casper initramfs-tools
  systemd-sysv systemd-resolved udev kmod dbus
  iproute2 iputils-ping ca-certificates sudo less nano
  zstd util-linux gdisk dosfstools e2fsprogs squashfs-tools parted
  grub-pc-bin grub-efi-amd64-bin grub2-common grub-common
  docker.io docker-compose-v2 git openssl nginx curl jq
  plymouth plymouth-label fonts-dejavu-core
  # Stability baseline: compressed swap, early OOM handling, time, firewall, security updates.
  systemd-zram-generator systemd-oomd systemd-timesyncd nftables unattended-upgrades netcat-openbsd
  # Wi-Fi (most cards also need WITH_FIRMWARE=1).
  iwd wireless-regdb
)
[ "$WITH_FIRMWARE" = 1 ] && packages+=(linux-firmware)
if [ "$PROFILE" = studio ]; then
  packages+=(
    # Light desktop with autologin; REAPER is an X11/GTK3 program.
    xserver-xorg-core xserver-xorg-input-libinput lightdm lightdm-gtk-greeter
    xfce4-session xfwm4 xfce4-panel xfdesktop4 xfce4-settings xfce4-terminal thunar xfconf
    dbus-user-session at-spi2-core adwaita-icon-theme librsvg2-common xdg-utils libgtk-3-0t64
    # Low-latency audio: PipeWire for ALSA, PulseAudio and JACK clients, realtime scheduling.
    pipewire pipewire-pulse pipewire-alsa pipewire-jack wireplumber rtkit pavucontrol alsa-utils
    # The REAPER assistant and the reaper-daemon MCP server (pure Python standard library).
    python3 xz-utils
  )
fi
in_root apt-get install -y -q --no-install-recommends "${packages[@]}"

log "install OpenClaw"
install -m 0755 "$OPENCLAW_BIN" "$rootfs/usr/local/bin/openclaw"
cp -a "$here/rootfs/." "$rootfs/"
[ "$PROFILE" = studio ] && cp -a "$here/profiles/studio/rootfs/." "$rootfs/"
echo "$PROFILE" > "$rootfs/etc/openclaw/profile"
# Optional apps: compose templates, started on demand with openclaw-apps.
rm -rf "$here/apps/univer/web/dist"
"$here/apps/stage.sh" "$rootfs/usr/share/openclaw/apps"
chown -R root:root "$rootfs/usr/share/openclaw"
install -d -m 0755 "$rootfs/usr/share/doc/openclaw"
install -m 0644 "$repo_root/MANUAL.md" "$repo_root/LICENSE" "$rootfs/usr/share/doc/openclaw/"
in_root useradd --system --home-dir /var/lib/openclaw --no-create-home --shell /usr/sbin/nologin openclaw
in_root systemctl enable openclaw-gateway.service openclaw-telegram.service systemd-networkd.service systemd-resolved.service \
  openclaw-tls.service nginx.service openclaw-apps-broker.socket openclaw-firewall.service \
  openclaw-selftest.service systemd-oomd.service systemd-timesyncd.service fstrim.timer openclaw-apps-backup.timer \
  unattended-upgrades.service iwd.service
if [ "$PROFILE" = studio ]; then
  # Desktop user without sudo; it shares /var/lib/openclaw-studio with the agent (group, setgid, umask 007).
  in_root groupadd --system openclaw-studio
  in_root useradd --create-home --shell /bin/bash --comment "OpenClaw estudio" \
    --groups audio,video,render,openclaw-studio estudio
  in_root usermod --append --groups openclaw-studio openclaw
  chmod 0755 "$rootfs/usr/local/bin/openclaw-studio-setup"
  in_root systemd-tmpfiles --create /etc/tmpfiles.d/openclaw-studio.conf
  in_root systemctl enable lightdm.service
  in_root systemctl set-default graphical.target
  in_root systemctl --global enable pipewire.socket pipewire-pulse.socket wireplumber.service
  # JACK programs (REAPER's JACK backend included) get PipeWire's libjack.
  [ -e "$rootfs/usr/lib/x86_64-linux-gnu/pipewire-0.3/jack/libjack.so.0" ] || die "pipewire-jack's libjack not found"
  echo /usr/lib/x86_64-linux-gnu/pipewire-0.3/jack > "$rootfs/etc/ld.so.conf.d/pipewire-jack-x86_64-linux-gnu.conf"
  in_root ldconfig
fi
in_root nft -c -f /etc/openclaw/firewall.nft || die "firewall rules do not parse"
# nginx serves only the TLS fronts (Gateway always, each optional app once enabled);
# the distribution's default site (port 80) is dropped.
rm -f "$rootfs/etc/nginx/sites-enabled/default"
ln -sf ../sites-available/openclaw-gateway "$rootfs/etc/nginx/sites-enabled/openclaw-gateway"
# Validate the nginx configuration with the packaged nginx and a throwaway certificate: the Gateway
# alone (the shipped state), then with every app front enabled (what openclaw-apps enable produces).
in_root /usr/local/sbin/openclaw-tls-cert >/dev/null
in_root nginx -t -q || die "nginx configuration test failed"
app_fronts=("$rootfs"/etc/nginx/sites-available/openclaw-app-*)
if [ ${#app_fronts[@]} -ne 4 ] || [ ! -f "${app_fronts[0]}" ]; then
  die "expected 4 app TLS fronts, found ${#app_fronts[@]}"
fi
for front in "${app_fronts[@]}"; do
  ln -sf "../sites-available/${front##*/}" "$rootfs/etc/nginx/sites-enabled/${front##*/}"
done
in_root nginx -t -q || die "nginx configuration test with the app fronts failed"
rm -f "$rootfs"/etc/nginx/sites-enabled/openclaw-app-*
rm -rf "$rootfs/var/lib/openclaw-tls"
# Docker only runs once an app is enabled (openclaw-apps enable starts it).
in_root systemctl disable docker.service docker.socket containerd.service
ln -sf /run/systemd/resolve/stub-resolv.conf "$rootfs/etc/resolv.conf"
echo openclaw > "$rootfs/etc/hostname"
printf '127.0.0.1 localhost\n127.0.1.1 openclaw\n::1 localhost ip6-localhost ip6-loopback\n' > "$rootfs/etc/hosts"
cat > "$rootfs/etc/casper.conf" <<'EOF'
export USERNAME="claw"
export USERFULLNAME="OpenClaw live"
export HOST="openclaw"
export BUILD_SYSTEM="Ubuntu"
export FLAVOUR="OpenClaw"
EOF
cat > "$rootfs/etc/apt/sources.list.d/openclaw-media.sources" <<'EOF'
# Packages shipped on the OpenClaw medium (live session only; the installer removes this file).
Types: deb
URIs: file:/cdrom/repo
Suites: ./
Trusted: yes
EOF
in_root passwd -l root >/dev/null

log "ARES boot artwork"
art=$WORK/art
rm -rf "$art"
python3 -I "$here/splash/render.py" "$art"
theme=$rootfs/usr/share/plymouth/themes/ares
install -d -m 0755 "$theme"
install -m 0644 "$art"/plymouth/*.png "$here/splash/ares.plymouth" "$here/splash/ares.script" "$theme/"
in_root update-alternatives --install /usr/share/plymouth/themes/default.plymouth default.plymouth \
  /usr/share/plymouth/themes/ares/ares.plymouth 300
in_root update-alternatives --set default.plymouth /usr/share/plymouth/themes/ares/ares.plymouth
# GRUB theme: on the medium for the live menu, and in the root for the installed system's menu.
grub_theme=$media/boot/grub/themes/ares
install -d -m 0755 "$grub_theme" "$rootfs/usr/share/grub/themes"
install -m 0644 "$art"/grub/*.png "$here/splash/theme.txt" "$grub_theme/"
dejavu=/usr/share/fonts/truetype/dejavu
for size in 14 16 18; do
  grub-mkfont -s "$size" -o "$grub_theme/dejavu-mono-$size.pf2" "$dejavu/DejaVuSansMono.ttf"
done
for size in 14 18; do
  grub-mkfont -s "$size" -o "$grub_theme/dejavu-mono-bold-$size.pf2" "$dejavu/DejaVuSansMono-Bold.ttf"
done
cp -a "$grub_theme" "$rootfs/usr/share/grub/themes/ares"

log "build initramfs"
in_root update-initramfs -u -k all

log "local package repository"
cp "$rootfs"/var/cache/apt/archives/*.deb "$media/repo/"
(cd "$media/repo" && dpkg-scanpackages --multiversion . /dev/null 2>/dev/null > Packages && gzip -9n -k Packages)

log "kernel and manifest"
install -m 0644 "$rootfs"/boot/vmlinuz-* "$media/casper/vmlinuz"
install -m 0644 "$rootfs"/boot/initrd.img-* "$media/casper/initrd"
# shellcheck disable=SC2016  # dpkg-query expands ${Package}/${Version} itself
in_root dpkg-query -W --showformat='${Package}\t${Version}\n' > "$media/casper/filesystem.manifest"

log "trim the root filesystem"
rm -f "$rootfs/usr/sbin/policy-rc.d"
in_root apt-get clean
rm -rf "$rootfs"/var/lib/apt/lists/* "$rootfs"/tmp/* "$rootfs"/var/tmp/* "$rootfs"/var/log/*.log \
       "$rootfs"/var/cache/debconf/*-old "$rootfs"/var/lib/dpkg/*-old
: > "$rootfs/etc/machine-id"
rm -f "$rootfs/var/lib/dbus/machine-id"

cleanup
mounted=()

log "squashfs"
du -sx --block-size=1 "$rootfs" | cut -f1 > "$media/casper/filesystem.size"
# mksquashfs reads SOURCE_DATE_EPOCH itself (and refuses -mkfs-time/-all-time alongside it).
mksquashfs "$rootfs" "$media/casper/filesystem.squashfs" -noappend -comp zstd -Xcompression-level 19 -quiet

log "boot files"
install -m 0644 "$here/boot/grub.cfg" "$media/boot/grub/grub.cfg"
# Studio: full preemption and threaded interrupts on every live entry (the installed system gets the
# same from /etc/default/grub.d/zz-openclaw-studio.cfg).
[ "$PROFILE" = studio ] && sed -i 's/boot=casper /boot=casper preempt=full threadirqs /' "$media/boot/grub/grub.cfg"
echo "OpenClaw $VERSION $ARCH ($SUITE) $(date -u -d "@$SOURCE_DATE_EPOCH" +%Y%m%d)" > "$media/.disk/info"
(cd "$media" && find . -type f -print0 | LC_ALL=C sort -z | xargs -0 sha256sum > "$WORK/sha256sums.txt")
# casper-md5check verifies the medium at boot against md5sum.txt (Ubuntu's format); without it the
# unit fails on every live boot and the system reports "degraded".
(cd "$media" && find . -type f -print0 | LC_ALL=C sort -z | xargs -0 md5sum > "$WORK/md5sum.txt")
mv "$WORK/sha256sums.txt" "$media/sha256sums.txt"
mv "$WORK/md5sum.txt" "$media/md5sum.txt"

log "ISO $OUT"
# Extra arguments go to "xorriso -as mkisofs" (no "--": after it xorriso would read native commands).
grub-mkrescue -o "$OUT" "$media" -V OPENCLAW -r -J -joliet-long
sha256sum "$OUT" | tee "$OUT.sha256"
ls -l "$OUT"
