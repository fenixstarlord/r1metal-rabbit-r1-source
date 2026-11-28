#!/usr/bin/env bash
# The device loop in one command: the gates, a build, a flash without a wipe, the boot answered, the safe opened, a smoke run, a screenshot and the log's tail.
set -euo pipefail
cd "$(dirname "$0")/.."
root=$(pwd -P)

# How long the rebooted firmware is given to come back and answer, in seconds, and how often it is looked for.
PING_TIMEOUT=120
PING_EVERY=2
# What the loop leaves here: logs/ is untracked because logs name networks, addresses and the device.
OUT=logs/loop

usage() {
    echo "usage: scripts/loop.sh [--no-gates]"
}

no_gates=0
for argument in "$@"; do
    case "$argument" in
        --no-gates) no_gates=1 ;;
        -h|--help) usage; exit 0 ;;
        *) echo "scripts/loop.sh: unknown argument: $argument" >&2; usage >&2; exit 2 ;;
    esac
done

# The device steps use macOS's USB and Keychain, and gates.sh runs in its Lima VM.
if [[ $(uname -s) != Darwin ]]; then
    echo "scripts/loop.sh: run this on the Mac: the gates run in the Lima VM and the safe's passphrase is in the macOS Keychain" >&2
    exit 1
fi

step=
started=0
begin() { step=$1; started=$SECONDS; printf '=== %s\n' "$step"; }
end() { printf '=== %s: %ss\n' "$step" "$((SECONDS - started))"; }
fail() { printf 'scripts/loop.sh: %s failed after %ss: %s\n' "$step" "$((SECONDS - started))" "$*" >&2; exit 1; }

if (( ! no_gates )); then
    begin gates
    scripts/gates.sh || fail "the gates did not pass"
    end
else
    printf '=== gates: skipped (--no-gates)\n'
fi

begin build
cargo r1 build || fail "the build failed"
end

begin flash
# flash keeps user data and asks no key only where the R1 runs r1metal with its safe open and keeps a key; an unlock or a
# wipe erases that key, asks for one, and the key is not typed here. A running r1metal is a bootloader that was unlocked
# to write it, so the open safe is all that tells flash what it will ask.
if ! cargo r1 devices 2>/dev/null | grep '^r1metal ' >/dev/null; then
    fail "the R1 is not running r1metal; connect it with its safe open, or flash it once by hand"
fi
if ! kept=$(cargo r1 sh key 2>/dev/null) || [[ $kept != kept ]]; then
    fail "cargo r1 flash would ask for an OpenAI key; flash once by hand (cargo r1 flash, the owner types the key there), open the safe and run the loop again"
fi
cargo r1 flash || fail "cargo r1 flash failed"
end

begin ping
# Poll the booted firmware's console until it answers ping, for at most PING_TIMEOUT; macOS asks to allow the accessory first.
deadline=$((SECONDS + PING_TIMEOUT))
until cargo r1 devices 2>/dev/null | grep '^r1metal ' >/dev/null && cargo r1 sh ping >/dev/null 2>&1; do
    if (( SECONDS >= deadline )); then
        fail "the firmware did not answer within ${PING_TIMEOUT}s; macOS usually asks \"Allow accessory to connect?\" after a reboot: click Allow, or set accessories to connect automatically when unlocked"
    fi
    sleep "$PING_EVERY"
done
end

begin safe
if ! security find-generic-password -s r1metal-safe >/dev/null 2>&1; then
    fail "the Keychain has no passphrase for r1metal-safe; store it once with: security add-generic-password -s r1metal-safe -a r1 -w"
fi
security find-generic-password -s r1metal-safe -w | cargo r1 sh passphrase || fail "the passphrase did not open the safe"
end

begin smoke
smoke_output=$(mktemp "${TMPDIR:-/tmp}/r1metal-smoke.XXXXXX") || fail "could not make a temporary file"
trap 'rm -f "$smoke_output"' EXIT
cargo r1 sh - < scripts/smoke.r1 | tee "$smoke_output" || fail "the smoke commands did not run"
if grep '^! ' "$smoke_output" >/dev/null; then
    fail "a smoke command was refused; the line above starts with '! '"
fi
rm -f "$smoke_output"
trap - EXIT
end

begin shot
mkdir -p "$OUT" || fail "could not make $OUT"
cargo r1 shot "$OUT/shot.png" || fail "cargo r1 shot failed"
end

begin logs
cargo r1 logs || fail "cargo r1 logs failed"
newest=$(find logs/device -type f -name log 2>/dev/null | sort | tail -n 1 || true)
[[ -n $newest ]] || fail "no day's log was copied"
tail -n 200 "$newest" > "$OUT/log-tail.txt" || fail "could not write $OUT/log-tail.txt"
end

printf 'screenshot: %s\n' "$root/$OUT/shot.png"
printf 'log tail: %s\n' "$root/$OUT/log-tail.txt"
echo "the loop passed"
