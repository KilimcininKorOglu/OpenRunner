#!/bin/sh
# Run the docker commands of the runner's job container, in the runner's
# order and with the runner's arguments (actions/runner,
# ContainerOperationProvider.cs, DockerCommandManager.cs, StepHost.cs:237-266),
# through docker_record.py, on a test machine. Every name, label and path is
# synthetic. Then the commands of the runner's stop step on a container and a
# network that do not exist, pulls of a repository and of a tag that do not
# exist, and the busybox pulls for the output of a tagged, an untagged, a
# digest and a tag with digest pull; the busybox images are removed afterwards.
#
#     sh docker_sequence.sh DIRECTORY
#
# DIRECTORY must not exist. It gets the recording (recording.jsonl) and, for
# each command, its arguments one per line (NN.args), its output (NN.out,
# NN.err) and its exit code (NN.code).
set -u

dir=$1
here=$(cd "$(dirname "$0")" && pwd)
mkdir -m 700 "$dir" || exit 1
work=$dir/_work
mkdir -p "$work/_temp/_github_home" "$work/_temp/_github_workflow" "$work/_actions" "$work/_tool" \
    "$work/repo/repo" "$dir/externals"
printf 'cat\necho out\necho err >&2\nexit 3\n' > "$work/_temp/script.sh"

label=0f1e2d
network=github_network_00112233445566778899aabbccddeeff
name=8f3c2a1b4d5e6f708192a3b4c5d6e7f8_ubuntu2404_a1b2c3
image=ubuntu:24.04

python3 "$here/docker_record.py" "$dir/docker.sock" "$dir/recording.jsonl" &
recorder=$!
tries=0
until [ -S "$dir/docker.sock" ] || [ $tries -ge 50 ]; do tries=$((tries + 1)); sleep 0.1; done
export DOCKER_HOST="unix://$dir/docker.sock"

step=0
run() {
    step=$((step + 1))
    out=$(printf '%s/%02d' "$dir" "$step")
    printf '%s\n' "$@" > "$out.args"
    "$@" > "$out.out" 2> "$out.err" < /dev/null
    echo $? > "$out.code"
}

# The runner passes these single quotes to docker (.NET does not treat them as
# quotes), so docker prints the version between them.
run docker version --format "'{{.Server.APIVersion}}'"
run docker version --format "'{{.Client.APIVersion}}'"
run docker ps --all --quiet --no-trunc --filter "label=$label"
run docker network prune --force --filter "label=$label"
run docker network create --label "$label" "$network"
run docker pull "$image"
run docker create --name "$name" --label "$label" --workdir /__w/repo/repo --network "$network" \
    -e "HOME=/github/home" -e GITHUB_ACTIONS=true -e CI=true \
    -v "/var/run/docker.sock":"/var/run/docker.sock" \
    -v "$work":"/__w" -v "$dir/externals":"/__e":ro -v "$work/_temp":"/__w/_temp" \
    -v "$work/_actions":"/__w/_actions" -v "$work/_tool":"/__t" \
    -v "$work/_temp/_github_home":"/github/home" -v "$work/_temp/_github_workflow":"/github/workflow" \
    --entrypoint "tail" "$image" "-f" "/dev/null"
id=$(cat "$dir/07.out")
run docker start "$id"
run docker ps --all --filter "id=$id" --filter status=running --no-trunc --format "{{.ID}} {{.Status}}"
run docker inspect --format "{{range .Config.Env}}{{println .}}{{end}}" "$id"
FOO=bar run docker exec -i --workdir /__w/repo/repo -e FOO "$id" sh -e /__w/_temp/script.sh
run docker rm --force "$id"
run docker network rm "$network"
run docker rm --force "$id"
run docker network rm "$network"
run docker pull openrunner-example/absent:1
run docker pull busybox:openrunner-absent
run docker pull busybox:1.37
run docker pull busybox
digest=$(env -u DOCKER_HOST docker image inspect --format '{{index .RepoDigests 0}}' busybox:1.37)
run docker pull "$digest"
run docker pull "busybox:1.37@${digest#*@}"

kill "$recorder"
wait "$recorder"
unset DOCKER_HOST
docker image rm busybox:1.37 busybox:latest > /dev/null
