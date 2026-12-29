# Only the private socket may be used by the edge service. Do not grant
# inheritable access to the directory database or its per-account keys.
valid_uuid "${cut:-}" || exit 20
(
    PATH=/usr/bin:/bin:/usr/sbin:/sbin
    export PATH
    remaining=900
    socket="$base/legacy/cuts/$cut/legacy.sock"
    while [ "$remaining" -gt 0 ] && kill -0 "$$" 2>/dev/null; do
        if [ -S "$socket" ] && [ ! -L "$socket" ] &&
           [ "$(stat -f '%u:%Lp' "$socket")" = 501:600 ] &&
           /usr/sbin/lsof -w -a -p "$$" -U -Fn 2>/dev/null | /usr/bin/grep -Fxq "n$socket"; then
            /bin/chmod +a "user:_nex_edge allow read,write" "$socket"
            exit 0
        fi
        remaining=$((remaining-1))
        sleep 0.1
    done
    exit 20
) </dev/null >/dev/null 2>&1 &
