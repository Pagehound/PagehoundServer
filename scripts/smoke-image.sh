#!/usr/bin/env bash
# No host mounts, published ports, model downloads or persistent test accounts.
set -euo pipefail
image=$1
variant=$2
device=()
if [[ $variant == cuda ]]; then
    if [[ -n ${PAGEHOUND_TEST_GPU:-} ]]; then
        device=(--gpus "device=$PAGEHOUND_TEST_GPU")
    else
        # Hosted runners supply no NVIDIA driver. Only libcuda may be absent.
        docker run --rm --network none --entrypoint /bin/sh "$image" -ec '
            for lib in libcudart libcublas libcublasLt; do
                test -s "/opt/pagehound/lib/$lib.so.13"
            done
            deps=$(ldd /usr/local/bin/pagehound)
            echo "$deps" | grep -q "libcublas.so.13 => /"
            if echo "$deps" | grep "not found" | grep -v "libcuda.so.1 "; then
                exit 1
            fi
        '
        exit 0
    fi
fi

docker run --rm "${device[@]}" --network none --read-only \
    --tmpfs /state:mode=0700,uid=10001,gid=10001 --tmpfs /books:mode=0555 \
    --entrypoint /bin/bash "$image" -euc '
    test "$(id -u)" = 10001
    test -s /usr/share/doc/pagehound/LICENSE
    test -s /usr/share/doc/pagehound/licenses/rust.txt
    pagehound --state /state init
    pagehound --state /state library-add Library /books
    head -c 32 /dev/urandom | base64 | pagehound --state /state user-add dev --library Library
    pagehound --state /state promote-admin dev
    pagehound --state /state scan
    pagehound --state /state serve &
    server=$!
    for attempt in {1..30}; do
        kill -0 "$server"
        if { exec 3<>/dev/tcp/127.0.0.1/8080; } 2>/dev/null; then
            printf "GET / HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n\r\n" >&3
            grep -q "Sign in · Pagehound" <&3
            exit 0
        fi
        sleep 0.5
    done
    exit 1
'
