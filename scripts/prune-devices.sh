#!/usr/bin/env bash
# Keep only the phones this fork supports, so an upstream sync cannot grow
# the build matrix on its own.
set -euo pipefail

if [ ! -f devices/supported.txt ]; then
  echo "devices/supported.txt is missing" >&2
  exit 1
fi

keep="$(sed -n 's/^- *`\([^`]*\)`.*/\1/p' devices/supported.txt)"
if [ -z "${keep}" ]; then
  echo "no codename found in devices/supported.txt" >&2
  exit 1
fi

echo "keeping devices: $(echo "${keep}" | tr '\n' ' ')"

for file in devices/*.toml; do
  [ -e "$file" ] || continue
  name="$(basename "$file" .toml)"
  if ! printf '%s\n' "${keep}" | grep -qx "${name}"; then
    echo "removing ${file}"
    git rm -q --ignore-unmatch "${file}" 2>/dev/null || rm -f "${file}"
  fi
done
