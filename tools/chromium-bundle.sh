#!/bin/sh
# Make Debian's Chromium self-contained under /opt/limen/chromium.
#
# Runtime refresh copies Limen-owned paths such as /opt/limen, never Debian's
# /usr. Disks created before Chromium became the default browser therefore
# never received it. Bundle the browser with the libraries it needs, except
# glibc and the graphics/display stack, which must match the system. RUNPATHs
# use $ORIGIN, so nothing relies on LD_LIBRARY_PATH leaking into programs the
# browser starts (for example a downloaded .exe opened in Wine).
set -eu

src=/usr/lib/chromium
dst=/opt/limen/chromium
deps=$dst/deps

test -x "$src/chromium"
rm -rf "$dst"
mkdir -p "$deps"
cp -a "$src/." "$dst/"

# Chromium is removed from dpkg after relocation. Keep the actual packages'
# copyright texts and source versions before that removal, including libraries
# copied below and the common licences referenced by Debian copyright files.
licenses=$dst/licenses
mkdir -p "$licenses/packages" "$licenses/common-licenses"
cp -L /usr/share/common-licenses/* "$licenses/common-licenses/"
: > "$licenses/packages.tsv"
: > "$licenses/bundled-files.tsv"

retain_package_notice() {
    package=$1
    doc_package=${package%%:*}
    mkdir -p "$licenses/packages/$package"
    cp -L "/usr/share/doc/$doc_package/copyright" "$licenses/packages/$package/copyright"
    dpkg-query -W -f='${binary:Package}\t${Version}\t${Architecture}\t${source:Package}\t${source:Version}\n' "$package" \
        >> "$licenses/packages.tsv"
}

retain_library_notice() {
    library=$1
    owners=$(dpkg-query -S "$library" 2>/dev/null || true)
    if test -z "$owners"; then
        owners=$(dpkg-query -S "$(readlink -f "$library")")
    fi
    test -n "$owners" || { printf 'no Debian package owns %s\n' "$library" >&2; return 1; }
    printf '%s\n' "$owners" | sed 's/: \/.*//' | tr ',' '\n' |
        while read -r package; do
            package=$(printf '%s' "$package" | tr -d ' ')
            retain_package_notice "$package"
            printf '%s\t%s\n' "$(basename "$library")" "$package" >> "$licenses/bundled-files.tsv"
        done
}

retain_package_notice chromium
retain_package_notice chromium-common

# System-provided libraries: glibc, the C++ runtime and the graphics/display
# stack (Mesa, GLVND, DRM, Vulkan, core X11/XCB, Wayland, VA-API). List X
# libraries explicitly: a pattern like libX* also matched libXNVCtrl, which
# older disks don't have, and the browser failed to start there.
x11='X11|X11-xcb|Xau|Xdmcp|Xext|Xfixes|Xi|Xrandr|Xrender|Xcomposite|Xdamage|Xcursor|Xinerama|Xxf86vm|Xtst'
system="/(ld-linux[^/]*|lib(c|m|dl|pthread|rt|resolv|util|anl|gcc_s|stdc\\+\\+|atomic|GL[^/]*|EGL[^/]*|gbm|drm[^/]*|vulkan|wayland-[^/]*|$x11|xcb[^/]*|xkbcommon[^/]*|xshmfence|va[^/]*)\\.so[^/]*)\$"

find "$dst" -maxdepth 1 -type f \( -name chromium -o -name '*.so' -o -name chrome_crashpad_handler \) \
    -exec ldd {} \; 2>/dev/null |
    awk '/=> \// { print $3 }' | sort -u | grep -Ev "$system" |
    while read -r library; do
        cp -L "$library" "$deps/"
        retain_library_notice "$library"
    done

# NSS dlopens its softoken, freebl and trust modules from libnss3's own
# directory; ldd can't see them.
if test -f "$deps/libnss3.so"; then
    for module in libsoftokn3.so libfreebl3.so libfreeblpriv3.so libnssdbm3.so libnssckbi.so; do
        cp -L "/usr/lib/aarch64-linux-gnu/$module" "$deps/"
        retain_library_notice "/usr/lib/aarch64-linux-gnu/$module"
    done
fi

for file in "$dst"/chromium "$dst"/chrome_crashpad_handler "$dst"/*.so; do
    test -f "$file" || continue
    patchelf --set-rpath '$ORIGIN/deps' "$file"
done
for file in "$deps"/*.so*; do
    patchelf --set-rpath '$ORIGIN' "$file"
done

# Every bundled object must resolve without the Debian package's private dir.
missing=$(find "$dst" -type f \( -name chromium -o -name '*.so*' \) -exec ldd {} \; 2>/dev/null | grep 'not found' || true)
test -z "$missing" || { printf '%s\n' "$missing" >&2; exit 1; }

icon=/usr/share/icons/hicolor/128x128/apps/chromium.png
test -f "$icon" && cp "$icon" "$dst/limen-browser.png"

sort -u "$licenses/packages.tsv" -o "$licenses/packages.tsv"
sort -u "$licenses/bundled-files.tsv" -o "$licenses/bundled-files.tsv"
dpkg-query -W -f='${Package} ${Version}\n' chromium chromium-common > "$dst/limen-bundle.lock"
