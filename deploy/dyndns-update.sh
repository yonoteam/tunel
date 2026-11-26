#!/usr/bin/env bash
# Update the public IP behind the WireGuard endpoint's dynamic DNS name so
# the endpoint published in the pairing QR remains reachable. The systemd
# timer runs this idempotent request every five minutes.
#
# Set DYNDNS_URL_TEMPLATE for providers whose API differs from DuckDNS's
# default. Providers such as No-IP and dyn.com have similar GET update APIs
# but may require different host, token/password and IP parameters.
#
# Required environment variables:
#   DYNDNS_HOST           hostname to update, e.g. myhouse.duckdns.org
#   DYNDNS_TOKEN          provider API token or password
# Optional environment variable:
#   DYNDNS_URL_TEMPLATE   URL containing __HOST__ and __TOKEN__ placeholders.
#                        Defaults to DuckDNS's update API.
#
# Usage:
#   DYNDNS_HOST=myhouse.duckdns.org DYNDNS_TOKEN=xxxx ./deploy/dyndns-update.sh

set -euo pipefail

: "${DYNDNS_HOST:?set DYNDNS_HOST (the dyndns hostname to update)}"
: "${DYNDNS_TOKEN:?set DYNDNS_TOKEN (the provider API token/password)}"

DYNDNS_URL_TEMPLATE="${DYNDNS_URL_TEMPLATE:-https://www.duckdns.org/update?domains=__HOST__&token=__TOKEN__&ip=}"

url="${DYNDNS_URL_TEMPLATE//__HOST__/$DYNDNS_HOST}"
url="${url//__TOKEN__/$DYNDNS_TOKEN}"

response="$(curl -fsS --max-time 10 "$url")"
echo "dyndns-update: $DYNDNS_HOST -> $response"
