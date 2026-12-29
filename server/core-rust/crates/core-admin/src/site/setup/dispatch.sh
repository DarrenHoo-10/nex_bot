usage() {
    echo 'usage: core-site install --plan | --apply' >&2
    exit 20
}
[ "$#" -eq 2 ] || usage
if [ "$1" = install ]; then
    case "$2" in --plan|--apply) ;; *) usage ;; esac
    admin=/Users/Shared/nexbot-local/ops/core-admin
    [ -f "$admin" ] && [ ! -L "$admin" ] && [ "$(stat -f '%u:%Lp' "$admin")" = 0:700 ] || exit 20
    exec "$admin" site "$@"
fi
