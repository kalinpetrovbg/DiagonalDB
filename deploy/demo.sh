#!/bin/bash
set -euo pipefail

if [[ ${1:-} == health ]]; then
    read -r site secret < /data/demo.keys
    exec 3<>/dev/tcp/127.0.0.1/7654
    printf 'AUTH %s %s\n' "$site" "$secret" >&3
    read -r reply <&3
    [[ $reply == "OK 0 0 0" ]]
    exit
fi
if (( $# )); then
    exec diagonal-server "$@"
fi

umask 077
if [[ ! -e /data/demo.keys ]]; then
    # Link a complete file exclusively. A restart always keeps the existing keys.
    tmp=$(mktemp /data/.keys.XXXXXXXX)
    trap 'rm -f -- "$tmp"' EXIT
    for site in London Paris Berlin; do
        token=$(od -An -v -N32 -tx1 /dev/urandom | tr -d ' \n')
        printf '%s %s\n' "$site" "$token" >> "$tmp"
    done
    ln "$tmp" /data/demo.keys
    rm -f -- "$tmp"
    trap - EXIT
fi
exec diagonal-server --listen 0.0.0.0:7654 --data /data/book --keys /data/demo.keys
