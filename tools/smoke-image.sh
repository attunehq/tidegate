#!/usr/bin/env bash
# Builds the image and runs it as compose.yaml does (Postgres, Mailpit, the migrations, the server),
# then checks what a deploy relies on: it becomes ready, turns mail on from its SMTP settings,
# serves the web app, the API, and its OAuth metadata, sends a person to Google to sign in, refuses an unsigned caller, makes an organization
# as an operator would, and stops cleanly when asked. The sign-off (tools/signoff.sh) runs it on every change; run it alone the same way. It needs no real Google client:
# nothing here finishes signing anyone in.
#
# With TIDEGATE_IMAGE set to an image reference, it checks that image instead of building one: the
# release workflow checks each image it publishes this way, pulled from the registry, so what is
# checked is what self-hosters pull. It tags the image `tidegate:local`, the name compose.yaml runs.
set -euo pipefail
cd "$(dirname "$0")/.."

export COMPOSE_PROJECT_NAME=tidegate-smoke
export TIDEGATE_PORT="${TIDEGATE_PORT:-18080}"
export MAILPIT_PORT="${MAILPIT_PORT:-18025}"
export GOOGLE_CLIENT_ID=smoke.apps.googleusercontent.com
export GOOGLE_CLIENT_SECRET=smoke
origin="http://localhost:$TIDEGATE_PORT"

trap 'docker compose down --volumes --remove-orphans >/dev/null 2>&1' EXIT

fail() {
  echo "smoke: $*" >&2
  docker compose logs --no-color >&2 || true
  exit 1
}

# The status a path answers with.
status() { curl --silent --output /dev/null --write-out '%{http_code}' "$origin$1"; }

expect() {
  local got
  got=$(status "$2")
  [ "$got" = "$1" ] || fail "GET $2 answered $got, not $1"
  echo "smoke: GET $2 -> $got"
}

if [ -n "${TIDEGATE_IMAGE:-}" ]; then
  docker pull --quiet "$TIDEGATE_IMAGE" >/dev/null
  docker tag "$TIDEGATE_IMAGE" tidegate:local
  build=--no-build
else
  build=--build
fi
docker compose up "$build" --detach --wait || fail "the stack did not become healthy"

expect 204 /health
expect 200 /ready
expect 200 /
expect 200 /budgets
expect 200 /openapi.json
expect 200 /.well-known/oauth-protected-resource/mcp
expect 200 /.well-known/oauth-authorization-server
expect 302 /auth/sign-in
expect 401 /tenants/org_smoke/budgets
expect 404 /assets/missing.js

# The SMTP variables compose.yaml passes turn mail on; it sets no Slack app, so Slack is off.
features=$(curl --silent "$origin/features")
[ "$features" = '{"mail":true,"slack":false,"githubApp":null}' ] ||
  fail "GET /features answered $features, not mail on, Slack off, and no GitHub App"
echo "smoke: GET /features -> mail on, Slack off, no GitHub App"

# Each answer below is read whole before it is searched. `curl ... | grep --quiet` fails now and then
# on a busy machine: grep leaves at its first match, and curl, still writing, fails the pipeline.
redirect=$(curl --silent --output /dev/null --write-out '%{redirect_url}' "$origin/auth/sign-in") ||
  fail "GET /auth/sign-in was cut off"
grep --quiet '^https://accounts\.google\.com/o/oauth2/v2/auth?client_id=smoke\.apps\.googleusercontent\.com&' <<<"$redirect" ||
  fail "signing in does not go to Google with the configured client"
page=$(curl --silent --include "$origin/budgets") || fail "GET /budgets was cut off"
grep --quiet --ignore-case "^x-frame-options: DENY" <<<"$page" ||
  fail "the page may be framed by another site"

# The build in the image holds compressed copies of its scripts, which a browser that accepts
# Brotli is sent in their place.
script=$(grep --only-matching --max-count=1 '/assets/index-[^"]*\.js' <<<"$page") ||
  fail "the page loads no script"
headers=$(curl --silent --output /dev/null --dump-header - --header 'accept-encoding: gzip, br' "$origin$script") ||
  fail "GET $script was cut off"
grep --quiet --ignore-case '^content-encoding: br' <<<"$headers" ||
  fail "GET $script is not sent compressed to a browser that accepts Brotli"
echo "smoke: GET $script -> Brotli"

# An operator's command, run in the image as docs/operating.md runs it: it prints the new id alone.
id=$(docker compose run --rm --no-deps tidegate create-organization Smoke smoke@example.test 2>/dev/null) ||
  fail "create-organization failed"
[[ "$id" =~ ^org_[A-Za-z0-9]+$ ]] || fail "create-organization printed '$id', not an organization's id"
echo "smoke: create-organization -> $id"

docker compose stop tidegate >/dev/null
code=$(docker inspect "$(docker compose ps --all --quiet tidegate)" --format '{{.State.ExitCode}}')
[ "$code" = "0" ] || fail "the server exited $code when asked to stop, not 0"
echo "smoke: stopped cleanly"
