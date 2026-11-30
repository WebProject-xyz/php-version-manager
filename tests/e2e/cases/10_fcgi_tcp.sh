#!/usr/bin/env bash
# FastCGI roundtrip over TCP — execute <?php echo "FCGI_OK"; ?>.
set -euo pipefail
source "$(dirname "$0")/../_lib.sh"

step "FastCGI roundtrip over TCP $FPM_TCP_ADDR"
rc=0
RESPONSE=$(fcgi_call "$FPM_TCP_ADDR" 'echo "FCGI_OK\n";' 2>&1) || rc=$?
echo "$RESPONSE"
[[ "$rc" -eq 0 ]] || fail "cgi-fcgi exited with $rc on $FPM_TCP_ADDR"
echo "$RESPONSE" | grep -q "FCGI_OK" || fail "TCP roundtrip did not return FCGI_OK"
ok "TCP FastCGI executed PHP"
