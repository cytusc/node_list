#!/usr/bin/env bash
# 汇总 build 矩阵上传的两个摘要为多架构镜像清单。
# 需要环境变量 IMAGE_NAME 与 IMAGE_TAGS（docker/metadata-action 输出的多行标签）。
set -euo pipefail

tag_args=()
while IFS= read -r tag; do
  [[ -n "$tag" ]] && tag_args+=(--tag "$tag")
done <<< "$IMAGE_TAGS"
images=()
for digest in /tmp/digests/*; do
  digest="${digest##*/}"
  [[ "$digest" =~ ^[0-9a-f]{64}$ ]]
  images+=("$IMAGE_NAME@sha256:$digest")
done
test "${#images[@]}" -eq 2
docker buildx imagetools create "${tag_args[@]}" "${images[@]}"
first_tag="${IMAGE_TAGS%%$'\n'*}"
digest=$(docker buildx imagetools inspect "$first_tag" --format '{{json .Manifest}}' | jq -er '.digest')
echo "digest=$digest" >> "$GITHUB_OUTPUT"