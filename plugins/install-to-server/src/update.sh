# Update only Homeport using the installed Compose files. DEST and HOME_DIR
# are supplied by the client. Never source or print .env (it contains secrets).
set -eu
umask 077
export LC_ALL=C
cd "$DEST"
[ -f compose.yaml ] && [ -f .env ] || {
  echo '::error::The installation files are missing. Install Homeport first.'
  exit 1
}

# Keep tracking managed images for Clean up, including the replaced digest.
MANIFEST=
for f in "$HOME_DIR/.homeport-install/added" /root/.homeport-install/added /home/*/.homeport-install/added; do
  if [ -f "$f" ]; then MANIFEST=$f; break; fi
done
image=$(docker compose config --images homeport)
remember_image() {
  [ -n "$MANIFEST" ] || return 0
  grep -qxF "image $image" "$MANIFEST" || return 0
  digest=$(docker image inspect -f '{{.Id}}' "$image" 2>/dev/null) || return 0
  grep -qxF "image $digest" "$MANIFEST" || echo "image $digest" >>"$MANIFEST"
}
remember_image
echo '::step::Downloading the Homeport image'
# Pull before touching the running container: a download failure leaves it up.
docker compose pull homeport 2>&1
remember_image
echo '::step::Updating Homeport'
# Caddy keeps port 80 and its certificates; Tinyauth keeps its sessions.
# Do not pull or recreate any other service, or rewrite the installed files.
docker compose up -d --no-deps --pull never --wait --wait-timeout 180 homeport 2>&1
