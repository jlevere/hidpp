#!/bin/zsh -f
# Run as a login agent watching <prefix>/var/hidpp/signing-request.
# Only sign the linked keg from this tap, never a path supplied by the marker.
set -euo pipefail
export PATH=/usr/bin:/bin:/usr/sbin:/sbin
umask 077
prefix=${1:?Homebrew prefix required}
config=$prefix/etc/hidpp/signing-identity
linked=$prefix/var/homebrew/linked/hidpp
stable=$prefix/var/hidpp/hidppd
[[ -f $config && -d $linked && $linked -ef $prefix/opt/hidpp ]] || exit 0
keg=${linked:A}
binary=$keg/bin/hidppd
[[ ${keg:h} == $prefix/Cellar/hidpp && -O $keg && -O $keg/bin && ! -L $keg/bin ]] || exit 1
[[ -f $binary && -x $binary && -O $binary && ! -L $binary ]] || exit 1
[[ $(plutil -extract source.tap raw "$keg/INSTALL_RECEIPT.json") == jlevere/tap ]] || exit 1

identity=$(<"$config")
[[ $identity =~ '^[A-Fa-f0-9]{40}$' ]] || exit 1
requirement="identifier \"com.jlevere.hidpp\" and certificate leaf = H\"$identity\""
if codesign --verify --strict -R="$requirement" "$binary" 2>/dev/null && cmp -s "$binary" "$stable"; then
  exit 0
fi

# Publish only verified copies. Never rewrite the running executable in place.
stage=$(mktemp -d "${stable:h}/stage.XXXXXXXX")
trap 'rm -r -- "$stage"' EXIT
cp "$binary" "$stage/hidppd"
if ! codesign --verify --strict -R="$requirement" "$stage/hidppd" 2>/dev/null; then
  codesign --verify --strict -R='identifier "hidppd"' "$stage/hidppd"
  chmod 700 "$stage/hidppd"
  codesign --force --sign "$identity" --identifier com.jlevere.hidpp --timestamp=none "$stage/hidppd"
fi
codesign --verify --strict -R="$requirement" "$stage/hidppd"
chmod 555 "$stage/hidppd"
cp "$stage/hidppd" "$stage/service"
[[ $linked -ef $keg && $prefix/opt/hidpp -ef $keg ]] || exit 1
mv -f "$stage/hidppd" "$binary"
mv -f "$stage/service" "$stable"
echo "Installed signed hidppd from $keg"

# Respect an explicitly stopped Homebrew service.
service=gui/$UID/sh.brew.hidpp
if launchctl print "$service" >/dev/null 2>&1; then
  launchctl kickstart -k "$service"
fi
