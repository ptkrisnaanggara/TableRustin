#!/usr/bin/env bash
# Tags the checked-out commit with the version in Cargo.toml and starts the
# Release workflow, when that version is newer than every version tag. Does
# nothing when it is not. Run by .github/workflows/tag.yml.
set -euo pipefail

version=$(sed -n 's/^version = "\(.*\)"/\1/p' Cargo.toml | head -1)
if ! [[ $version =~ ^[0-9]+\.[0-9]+\.[0-9]+$ ]]; then
  echo "::error::The version in Cargo.toml is \"$version\", not like 1.2.3."
  exit 1
fi
tag="v$version"
commit=$(git rev-parse HEAD)

git fetch --quiet --tags origin
if tagged=$(git rev-parse --quiet --verify "refs/tags/$tag^{commit}"); then
  if [ "$tagged" != "$commit" ]; then
    echo "$tag is already released; the version has not changed."
    exit 0
  fi
  echo "$tag is already on this commit."
else
  newest=$(git tag --list 'v[0-9]*' | sed 's/^v//' | sort -V | tail -1)
  if [ -n "$newest" ] &&
    [ "$(printf '%s\n' "$newest" "$version" | sort -V | tail -1)" != "$version" ]; then
    echo "::error::Cargo.toml says $version, but v$newest is already tagged."
    exit 1
  fi
  git tag "$tag" "$commit"
  git push origin "refs/tags/$tag"
  echo "Tagged $commit as $tag."
fi

# A tag pushed with the workflow's own token does not start other workflows,
# so start the release here, unless someone pushed the tag by hand and it is
# already running.
runs=$(gh run list --workflow release.yml --branch "$tag" --json databaseId --jq length)
if [ "$runs" -gt 0 ]; then
  echo "The release of $tag has already been started."
else
  gh workflow run release.yml --ref "$tag"
  echo "::notice::Started the release of $tag."
fi
