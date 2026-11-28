# Removes homeport: its containers, the images and folders install.sh added
# (as its manifest lists them) and the panel file. Docker and other packages,
# package sources and the IPv6 setting stay, like everything the server had. Runs as
# root; the client puts DEST (the installation it knows, also without a
# manifest), STAGE and HOME_DIR (the home folder of the SSH login) in front.
# The client reads "::step::" and "::error::" lines like install.sh's.
#
# Every step may run again: a failed or interrupted run is finished by the next.
set -eu
export LC_ALL=C
# In the home folder of the login that installed first; any login finds it.
MANIFEST=
for f in "$HOME_DIR/.homeport-install/added" /root/.homeport-install/added /home/*/.homeport-install/added; do
  if [ -f "$f" ]; then MANIFEST=$f; break; fi
done
PROJECT=homeport

step() { echo "::step::$*"; }
die() { echo "::error::$*"; exit 1; }
trap 'exit 1' HUP INT TERM PIPE
# Values of one kind of manifest line.
listed() {
  if [ -f "$MANIFEST" ]; then sed -n "s/^$1 //p" "$MANIFEST"; fi
}

[ "$(id -u)" = 0 ] || die 'Root or sudo access is required.'
[ -n "$MANIFEST" ] || echo "The server has no list of what the installer added: removing the installation in $DEST only."

if command -v docker >/dev/null && docker info >/dev/null 2>&1; then
  step 'Removing the homeport containers'
  projects=$(docker ps -a --format '{{.Label "com.docker.compose.project"}}' | grep -x "$PROJECT" | sort -u || true)
  for p in $projects; do
    docker ps -aq --filter "label=com.docker.compose.project=$p" | xargs -r docker rm -f
    docker network ls -q --filter "label=com.docker.compose.project=$p" | xargs -r docker network rm || true
  done
  # Names first, then the versions an update replaced.
  for image in $(listed image); do
    docker rmi "$image" >/dev/null 2>&1 || true
  done
fi

step 'Removing the installation folder'
# Only the installer's files: the folder may hold other things.
{ listed folder; echo "$DEST -"; } | while read -r folder created; do
  [ -n "$folder" ] && [ "$folder" != / ] || continue
  if [ -e "$folder/compose.yaml" ] || [ -e "$folder/data" ]; then echo "Removing $folder"; fi
  rm -rf -- "$folder/compose.yaml" "$folder/Caddyfile" "$folder/.env" "$folder/data"
  [ "$created" != - ] || continue
  # Empty folders up to the topmost the installer created.
  d=$folder
  while rmdir -- "$d" 2>/dev/null && [ "$d" != "$created" ]; do d=$(dirname "$d"); done
done
rm -f -- "$HOME_DIR/homeport-panel.txt"
for d in /tmp/homeport-install.*; do
  if [ "$d" != "$STAGE" ] && [ -d "$d" ]; then rm -rf -- "$d"; fi
done

if [ -n "$MANIFEST" ]; then rm -rf -- "${MANIFEST%/*}"; fi
echo 'homeport is removed from the server'
