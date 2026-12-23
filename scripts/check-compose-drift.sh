#!/usr/bin/env bash
# Fails when the security-relevant settings of deploy/compose.yml (published) and docker/compose.qgate.yml
# (local build) differ: networks, per-service isolation, commands, environment, volumes, published ports and resource limits.
# Also fails when the review runner can see the Evidence work folder or shares a network with the Evidence runner.
set -euo pipefail

root="$(cd "$(dirname "$0")/.." && pwd)"
work="$(mktemp -d)"
trap 'rm -rf "$work"' EXIT

printf 'REPOS_PATH=/dummy/repos\n' >"$work/qgate.env"

# Images and build sections legitimately differ and are not projected.
projection='
  {
    networks: (.networks // {} | map_values({internal: (.internal // false)})),
    services: (.services | map_values({
      read_only: (.read_only // false),
      user,
      privileged: (.privileged // false),
      cap_add: (.cap_add // [] | sort),
      cap_drop: (.cap_drop // [] | sort),
      devices: (.devices // []),
      network_mode,
      pid,
      ipc,
      userns_mode,
      entrypoint,
      command,
      environment: (.environment // {}),
      extra_hosts: (.extra_hosts // [] | sort),
      security_opt: (.security_opt // [] | sort),
      tmpfs: (.tmpfs // [] | sort),
      networks: (.networks // {} | keys | sort),
      env_file: ((.env_file // []) | length > 0),
      volumes: ([.volumes[]? | {type, source, target, read_only: (.read_only // false)}] | sort_by(.target)),
      ports: ([.ports[]? | {host_ip: (.host_ip // ""), published: ((.published // "") | tostring), target: (.target | tostring)}] | sort_by(.target)),
      pids_limit,
      mem_limit,
      deploy
    }))
  }'

project() {
  docker compose -f "$1" --project-directory "$work" --env-file "$work/qgate.env" \
    config --no-env-resolution --format json | jq -S "$projection"
}

project "$root/docker/compose.qgate.yml" >"$work/local.json"
project "$root/deploy/compose.yml" >"$work/published.json"

if ! diff -u --label docker/compose.qgate.yml --label deploy/compose.yml \
  "$work/local.json" "$work/published.json"; then
  echo "Security settings drifted between docker/compose.qgate.yml and deploy/compose.yml." >&2
  exit 1
fi

if ! jq -e '[.services["qgate-runner"].volumes[].target] | index("/evidence-work") == null' \
  "$work/published.json" >/dev/null; then
  echo "qgate-runner must not mount /evidence-work: reviewed code would see Evidence runs." >&2
  exit 1
fi
for network in "" runner none; do
  shared="$(QGATE_RUNNER_NETWORK="$network" docker compose -f "$root/deploy/compose.yml" --project-directory "$work" \
    --env-file "$work/qgate.env" config --no-env-resolution --format json |
    jq -c '[.services["qgate-runner", "qgate-evidence-runner"].networks | keys] | .[0] - (.[0] - .[1])')"
  if [ "$shared" != "[]" ]; then
    echo "QGATE_RUNNER_NETWORK='$network' puts both runners on $shared: reviewed code could reach Evidence flows." >&2
    exit 1
  fi
done
echo "compose security settings match"
