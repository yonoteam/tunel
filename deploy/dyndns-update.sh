#!/usr/bin/env bash
# Minimal dynamic-DNS updater.
#
# tunel's WireGuard endpoint is a home connection with no static IP. This
# script pushes the current public IP to a dyndns provider so the
# `[wg] endpoint` published in the pairing QR stays reachable. Run it
# periodically (see deploy/dyndns-update.timer + deploy/dyndns-update.service,
# or the cron entry documented there) — it is idempotent and cheap (a single
# curl call), so a tight interval (every 5 minutes) is fine.
#
# Home connections often have no static address, so this targets a generic
# provider's update API.
# (e.g. duckdns.org, No-IP, dyn.com — all expose a similar
# "GET https://.../update?hostname=...&token/password=...&ip=..." shape).
# Adjust DYNDNS_URL_TEMPLATE for your provider if it differs.
#
# Required env:
#   DYNDNS_HOST      the dyndns hostname to update (e.g. "myhouse.duckdns.org")
#   DYNDNS_TOKEN     the provider's API token / password
# Optional env:
#   DYNDNS_URL_TEMPLATE   URL with __HOST__ and __TOKEN__ placeholders.
#                         Default: DuckDNS's update API.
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
