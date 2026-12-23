#!/usr/bin/env bash
# SPDX-License-Identifier: GPL-2.0-only
# Real media without public network, published ports, host data or credentials.
set -euo pipefail

gateway_image="${1:?Usage: bash scripts/check-gateway-container.sh LOCAL_GATEWAY_IMAGE}"
backend_root=$(cd -- "$(dirname -- "${BASH_SOURCE[0]}")/.." && pwd)
backend_revision=$(git -C "$backend_root" rev-parse HEAD)
gateway_image_id=$(docker image inspect "$gateway_image" --format '{{.Id}}')
if [[ ! "$gateway_image_id" =~ ^sha256:[0-9a-f]{64}$ ]]; then
  echo 'The gateway must be an existing local image with an exact content ID.' >&2
  exit 1
fi

fixture_repo=viptv-backend-gateway-fixture
parent_repo=viptv-qualification-parent
stage_label=tech.syek.viptv.fixture.stage=build
fixture_parent="${parent_repo}:${gateway_image_id#sha256:}"
fixture_image="${fixture_repo}:${backend_revision:0:12}-${gateway_image_id:7:12}"

fixture_lock=${VIPTV_FIXTURE_LOCK:-/tmp/viptv-backend-gateway-fixture.lock}
if [[ ! -e "$fixture_lock" ]]; then
  lock_umask=$(umask)
  umask 000
  : >> "$fixture_lock" 2>/dev/null || true
  umask "$lock_umask"
fi
exec {lock_fd}<"$fixture_lock"
if ! flock -n "$lock_fd"; then
  echo 'Waiting for another gateway fixture check to release its images.' >&2
  flock "$lock_fd"
fi

list_fixture_tags() {
  docker image ls --filter "reference=${fixture_repo}:*" --format '{{.Repository}}:{{.Tag}}' 2>/dev/null || true
}

list_parent_tags() {
  docker image ls --filter "reference=${parent_repo}:*" --format '{{.Repository}}:{{.Tag}}' 2>/dev/null || true
}

fixture_tags_newest_first() {
  local tag created
  while IFS= read -r tag; do
    [[ -n "$tag" ]] || continue
    [[ "$tag" == "$fixture_repo":* ]] || continue
    created=$(docker image inspect "$tag" --format '{{.Created}}' 2>/dev/null || true)
    printf '%s\t%s\n' "${created:-0001-01-01T00:00:00Z}" "$tag"
  done < <(list_fixture_tags) | LC_ALL=C sort -r | cut -f2-
}

stage_images_newest_first() {
  local id created
  while IFS= read -r id; do
    [[ -n "$id" ]] || continue
    created=$(docker image inspect "$id" --format '{{.Created}}' 2>/dev/null || true)
    printf '%s\t%s\n' "${created:-0001-01-01T00:00:00Z}" "$id"
  done < <(docker image ls --all --filter "label=${stage_label}" --format '{{.ID}}' 2>/dev/null || true) \
    | LC_ALL=C sort -r | cut -f2-
}

remove_fixture_image() {
  local tag=$1 id parent count
  local -a parents=()
  id=$(docker image inspect "$tag" --format '{{.Id}}' 2>/dev/null || true)
  if [[ "$id" == sha256:* ]]; then
    parent=$(docker image inspect "$id" --format '{{.Parent}}' 2>/dev/null || true)
    while [[ "$parent" == sha256:* ]]; do
      count=$(docker image inspect "$parent" --format '{{len .RepoTags}}' 2>/dev/null || true)
      [[ "$count" == 0 ]] || break
      parents+=("$parent")
      parent=$(docker image inspect "$parent" --format '{{.Parent}}' 2>/dev/null || true)
    done
  fi
  if docker image rm "$tag" >/dev/null 2>&1; then
    for parent in "${parents[@]}"; do
      docker image rm "$parent" >/dev/null 2>&1 || break
    done
  fi
}

remove_fixture_leftovers() {
  local tag kept=0
  while IFS= read -r tag; do
    [[ -n "$tag" ]] || continue
    [[ "$tag" == "$fixture_image" ]] && continue
    if (( kept < 2 )); then
      kept=$((kept + 1))
      continue
    fi
    remove_fixture_image "$tag"
  done < <(fixture_tags_newest_first)
}

remove_parent_leftovers() {
  local -A referenced=()
  local tag gateway parent hash
  while IFS= read -r tag; do
    [[ -n "$tag" ]] || continue
    gateway=$(docker image inspect "$tag" --format '{{index .Config.Labels "tech.syek.viptv.fixture.gateway-image"}}' 2>/dev/null || true)
    gateway=${gateway#sha256:}
    [[ -n "$gateway" ]] && referenced["$gateway"]=1
  done < <(list_fixture_tags)
  while IFS= read -r parent; do
    [[ -n "$parent" ]] || continue
    [[ "$parent" == "$parent_repo":* ]] || continue
    hash=${parent#"$parent_repo":}
    [[ -n "${referenced[$hash]:-}" ]] && continue
    docker image rm "$parent" >/dev/null 2>&1 || true
  done < <(list_parent_tags)
}

remove_stage_images() {
  local id
  while IFS= read -r id; do
    [[ -n "$id" ]] || continue
    docker image rm "$id" >/dev/null 2>&1 || true
  done < <(stage_images_newest_first)
}

container_id=''
cleanup() {
  local status=$?
  trap - EXIT INT TERM
  set +e
  if [[ -n "$container_id" ]]; then
    docker container rm --force --volumes "$container_id" >/dev/null 2>&1
  fi
  remove_fixture_leftovers
  remove_parent_leftovers
  remove_stage_images
  exit "$status"
}
trap cleanup EXIT
trap 'exit 130' INT
trap 'exit 143' TERM

# Archive tracked source only: never send ignored developer env/data to Docker.
git -C "$backend_root" cat-file -e "$backend_revision:scripts/gateway-fixture.Dockerfile"
docker image tag "$gateway_image_id" "$fixture_parent"
printf 'Backend revision: %s\nGateway image: %s\n' "$backend_revision" "$gateway_image_id"
git -C "$backend_root" archive --format=tar "$backend_revision" server fixtures scripts/gateway-fixture.Dockerfile \
  | docker build --pull=false \
      --build-arg "GATEWAY_IMAGE=$fixture_parent" \
      --build-arg "GATEWAY_REVISION_IMAGE=$gateway_image_id" \
      --build-arg "BACKEND_REVISION=$backend_revision" \
      --file scripts/gateway-fixture.Dockerfile --tag "$fixture_image" -

# Root/NET_ADMIN are test-only, required to add the fixture address to this
# private loopback. The test independently asserts that no other NIC exists.
# This does not qualify the production gateway's non-root execution envelope.
container_id=$(docker run --detach --pull=never --init --user 0:0 \
  --network none --read-only --no-healthcheck \
  --cap-drop ALL --cap-add NET_ADMIN --security-opt no-new-privileges \
  --tmpfs /tmp:rw,nosuid,nodev,size=512m \
  --memory 1g --memory-swap 1g --pids-limit 256 --cpus 2 \
  "$fixture_image")
if [[ ! "$container_id" =~ ^[0-9a-f]{64}$ ]]; then
  echo 'Docker did not return a valid new container ID.' >&2
  exit 1
fi
if ! result=$(timeout --signal=TERM --kill-after=5s 120s docker wait "$container_id"); then
  docker logs "$container_id" >&2 || true
  echo 'Isolated gateway fixture did not finish within its bound.' >&2
  exit 1
fi
test_output=$(docker logs "$container_id" 2>&1)
printf '%s\n' "$test_output"
if [[ "$result" != 0 ]]; then
  printf 'Isolated gateway fixture failed with status %s.\n' "$result" >&2
  exit 1
fi
if ! grep -Fq 'test gateway::playback_tests::isolated_backend_gateway_real_media_lifecycle ... ok' <<< "$test_output" \
  || ! grep -Fq 'test result: ok. 1 passed; 0 failed; 0 ignored;' <<< "$test_output"; then
  echo 'The named real-media test did not execute exactly once; zero filtered tests are not acceptance.' >&2
  exit 1
fi
echo 'Isolated real-media lifecycle passed; disposable container/data removed on exit.'
