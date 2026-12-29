#!/bin/sh
# SPDX-FileCopyrightText: 2026 ReikaDE contributors
# SPDX-License-Identifier: GPL-3.0-or-later
#
# Checks the installed package: its files, and that the compositor starts
# (headless, without Xwayland) and ends at the end of a script. CI runs it
# after installing the package; ROOT checks a package unpacked elsewhere.
set -eu
root=${ROOT:-}

for file in usr/bin/reika-comp usr/share/licenses/reika-comp/GPL-3.0-or-later.txt; do
    [ -e "$root/$file" ] || { echo "missing: /$file" >&2; exit 1; }
done

# Unpacked elsewhere, by a user, it is lost.
if [ -z "$root" ] && ! getcap /usr/bin/reika-comp | grep -q 'cap_sys_nice=p$'; then
    echo "reika-comp has no permission to draw first" >&2
    exit 1
fi

dir=$(mktemp -d)
trap 'rm -rf "$dir"' EXIT
mkdir -m 700 "$dir/run"
printf 'wait 500\nquit\n' > "$dir/script"
if ! env -i HOME="$dir" PATH=/usr/bin XDG_RUNTIME_DIR="$dir/run" XDG_CONFIG_HOME="$dir/config" \
    XDG_STATE_HOME="$dir/state" timeout 60 "$root/usr/bin/reika-comp" --backend headless \
    --socket reika-package-check --no-xwayland --script "$dir/script" > "$dir/log" 2>&1; then
    cat "$dir/log" >&2
    echo "reika-comp did not start and end" >&2
    exit 1
fi
grep -q "script: quit" "$dir/log" || { cat "$dir/log" >&2; echo "the script did not run" >&2; exit 1; }
echo "reika-comp: the files are there; it starts headless and ends"
