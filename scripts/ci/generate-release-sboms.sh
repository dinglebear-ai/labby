#!/usr/bin/env bash
set -euo pipefail
syft_bin=${SYFT_BIN:-syft}
: "${RELEASE_TAG:?RELEASE_TAG is required}" "${GITHUB_REPOSITORY:?GITHUB_REPOSITORY is required}"
# Uploaded release assets are immutable, so scanning the same subject for the
# same tag again must give the same bytes. Syft stamps the current time and a
# random namespace on each document; use the release commit's time and the
# subject's digest instead.
SOURCE_DATE_EPOCH=${SOURCE_DATE_EPOCH:-$(git -C "$(dirname "${BASH_SOURCE[0]}")" log -1 --format=%ct)}
export SOURCE_DATE_EPOCH
subject_dir=
trap 'rm -rf "${subject_dir:-}"' EXIT

scan() {
  local subject=$1 output=$2
  subject_dir=$(mktemp -d)
  case "$subject" in
    *.tar.gz) tar -xzf "$subject" -C "$subject_dir" ;;
    *.zip) unzip -q "$subject" -d "$subject_dir" ;;
    *) cp "$subject" "$subject_dir/" ;;
  esac
  # Without a source name the document is named after the temporary directory.
  "$syft_bin" "dir:$subject_dir" --source-name "$subject" -o "spdx-json=$output"
  rm -rf "$subject_dir"
  python3 - "$subject" "$output" <<'PY'
import datetime, hashlib, json, os, pathlib, sys

subject, output = map(pathlib.Path, sys.argv[1:])
digest = hashlib.sha256(subject.read_bytes()).hexdigest()
created = datetime.datetime.fromtimestamp(int(os.environ["SOURCE_DATE_EPOCH"]), datetime.timezone.utc)
document = json.loads(output.read_text(encoding="utf-8"))
document["documentNamespace"] = (
    f"https://github.com/{os.environ['GITHUB_REPOSITORY']}/releases/download/"
    f"{os.environ['RELEASE_TAG']}/{output.name}/sha256-{digest}"
)
document["creationInfo"]["created"] = created.strftime("%Y-%m-%dT%H:%M:%SZ")
output.write_text(json.dumps(document, ensure_ascii=False) + "\n", encoding="utf-8")
PY
}

for archive in lab-*.tar.gz lab-*.zip; do
  [[ -f "$archive" ]] || continue
  case "$archive" in
    *.tar.gz) scan "$archive" "${archive%.tar.gz}.spdx.json" ;;
    *.zip) scan "$archive" "${archive%.zip}.spdx.json" ;;
  esac
done
installer=labby-install.sh
[[ -f "$installer" ]] || { echo "missing installer subject: $installer" >&2; exit 1; }
scan "$installer" "$installer.spdx.json"
