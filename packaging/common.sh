# Shared packaging helpers. Sourced by packaging/build-*.sh after
# they cd to the repo root. Not a standalone script.

# Echo the version to package: the argument if given, else the Cargo
# workspace version. A given version that does not match Cargo.toml
# is a hard error (mislabeled artifacts), never a silent rename.
vp_version() {
  if [ -n "${1:-}" ]; then
    packaging/check-version.sh "$1" >/dev/null
    echo "${1#v}"
  else
    packaging/check-version.sh --print
  fi
}

# Generate (or reuse a fresh) third-party license bundle for this
# arch and echo its path. Regenerates when Cargo.lock is newer.
vp_licenses() {
  arch="$(uname -m)"
  out="target/dist/THIRD-PARTY-LICENSES-${arch}.txt"
  mkdir -p target/dist
  if [ ! -f "$out" ] || [ Cargo.lock -nt "$out" ]; then
    python3 packaging/generate-licenses.py \
      --target "${arch}-unknown-linux-gnu" \
      --packages vaultplay-ui,vaultplay-cli,vaultplay-exec \
      --output "$out" >&2
  fi
  echo "$out"
}

# Fail loudly when a required release binary is missing, instead of
# packaging a partial set.
vp_require_binaries() {
  for bin in vaultplay sandbox vaultplay-room-helper; do
    if [ ! -x "target/release/$bin" ]; then
      echo "error: missing target/release/$bin; build first: cargo build --workspace --release --locked" >&2
      exit 1
    fi
  done
}
