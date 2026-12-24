#!/usr/bin/env bash
# 为 GitHub Actions self-hosted runner 预填充 action 本地缓存（macOS / Linux）。
#
# 用法：
#   scripts/prepare_runner_action_cache.sh <cache-dir> [workflow-file]
#
# 示例：
#   scripts/prepare_runner_action_cache.sh "$HOME/actions-runner-craft-rs/_action-cache"
#
# 然后在 runner 根目录 .env 中设置：
#   ACTIONS_RUNNER_ACTION_ARCHIVE_CACHE=<cache-dir 绝对路径>
#   ACTIONS_RUNNER_SYMLINK_CACHED_ACTIONS=true
# 并重启 runner 服务。之后 runner 会直接软链缓存中的解包 action，避免每个 job 重新下载。

set -euo pipefail

cache_dir="${1:?用法: scripts/prepare_runner_action_cache.sh <cache-dir> [workflow-file]}"
script_dir="$(cd "$(dirname "$0")" && pwd)"
workflow_file="${2:-$script_dir/../.github/workflows/craft-rs-agent.yml}"

command -v curl >/dev/null 2>&1 || {
  echo "需要 curl" >&2
  exit 1
}
command -v tar >/dev/null 2>&1 || {
  echo "需要 tar" >&2
  exit 1
}

mkdir -p "$cache_dir"
cache_dir="$(cd "$cache_dir" && pwd)"
tmp_dir="$(mktemp -d)"
trap 'rm -rf "$tmp_dir"' EXIT

refs="$(
  grep -E 'uses:[[:space:]]+[A-Za-z0-9_.-]+/[A-Za-z0-9_.-]+@[0-9a-f]{40}' "$workflow_file" |
    sed -E 's/.*uses:[[:space:]]+([^[:space:]]+).*/\1/' |
    sort -u
)"

if [ -z "$refs" ]; then
  echo "未在 $workflow_file 中找到固定 commit 的外部 action" >&2
  exit 1
fi

while IFS= read -r action; do
  [ -n "$action" ] || continue

  repo_ref="${action%@*}"
  sha="${action#*@}"
  cache_key="${repo_ref//\//_}"
  dest="$cache_dir/$cache_key/$sha"

  if [ -d "$dest" ]; then
    nested_count="$(find "$dest" -mindepth 1 -maxdepth 1 -type d | wc -l | tr -d ' ')"
    if [ "$nested_count" = "1" ]; then
      echo "已缓存：$action"
      continue
    fi
  fi

  echo "下载并解包：$action"
  work_dir="$tmp_dir/$cache_key-$sha"
  archive_file="$tmp_dir/$cache_key-$sha.tar.gz"
  mkdir -p "$work_dir"
  curl -fsSL --retry 3 --retry-delay 2 \
    "https://codeload.github.com/$repo_ref/tar.gz/$sha" \
    -o "$archive_file"
  tar -xzf "$archive_file" -C "$work_dir"

  nested_count="$(find "$work_dir" -mindepth 1 -maxdepth 1 -type d | wc -l | tr -d ' ')"
  nested_dir="$(find "$work_dir" -mindepth 1 -maxdepth 1 -type d)"
  if [ "$nested_count" != "1" ] || [ ! -d "$nested_dir" ]; then
    echo "action 归档结构异常：$action" >&2
    exit 1
  fi

  mkdir -p "$(dirname "$dest")"
  rm -rf "$dest"
  mv "$work_dir" "$dest"
done <<< "$refs"

echo "缓存目录已就绪：$cache_dir"
