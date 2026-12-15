#!/bin/bash
# /// ci
# needs = ["build-linux-amd64", "build-linux-arm64", "build-windows-amd64", "build-darwin-arm64", "check-linux-amd64", "check-linux-arm64", "check-windows-amd64", "check-darwin-arm64"]
# machine = "sadala"
# secrets = ["ZEUGHAUS_UPDATE_KEY", "ZEUGHAUS_GITHUB_TOKEN"]
# timeout_minutes = 60
# publish = true
# [env]
# GITHUB_REPO = "tuco86/zeughaus"
# UPDATES_DIR = "/var/www/zeughaus-updates"
# ///
# Collects the four platform archives into one signed release bundle and
# publishes it as the job's output, which the CI keeps as the release of
# the pipeline's channel: what the installed daemons, CIs and editors follow
# and deploy/bootstrap.sh installs from. For nightly and tag events it also
# becomes a GitHub release. Runs no cargo: the bundling tool is the zh of
# the linux-arm64 archive, which is why this job needs sadala (aarch64).
set -euo pipefail

. "$CI_WORKSPACE/.zeughaus-ci/build.sh"
version=$(version)

channel=$CI_CHANNEL
if [ "$CI_EVENT" = tag ] && [ "$CI_REF" != "v$version" ]; then
    echo "tag $CI_REF does not match workspace version $version"
    exit 1
fi

work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT

platforms="linux-amd64 linux-arm64 windows-amd64 darwin-arm64"
mkdir "$work/files"
for p in $platforms; do
    dir="$CI_INPUTS/build-$p"
    if [ ! -d "$dir" ]; then
        echo "no output of job build-$p in $CI_INPUTS"
        exit 1
    fi
    cp -L "$dir"/* "$work/files/"
done

if [ "$(uname -m)" != aarch64 ]; then
    echo "publish needs an aarch64 host to run the linux-arm64 zh, this is $(uname -m)"
    exit 1
fi
mkdir "$work/tool"
tar -C "$work/tool" -xzf "$work/files/zeughaus-$version-linux-arm64.tar.gz" \
    --strip-components=1 "zeughaus-$version-linux-arm64/zh"

"$work/tool/zh" release bundle --channel "$channel" --build "$CI_PIPELINE" \
    --sha "$CI_SHA" --version "$version" --out "$work/bundle" "$work"/files/*
unset ZEUGHAUS_UPDATE_KEY
"$work/tool/zh" release verify "$work/bundle"
# The release the CI keeps.
cp "$work/bundle"/* "$CI_OUTPUT/"
# Caddy runs as another user.
chmod -R a+rX "$work/bundle"

# The former update channel, until every host follows the CI's releases:
# one directory per build and `latest` naming the newest.
# A rerun of an older pipeline never moves `latest` backwards.
dest="$UPDATES_DIR/$channel"
mkdir -p "$dest"
if [ -f "$dest/latest" ] && [ "$(cat "$dest/latest")" -ge "$CI_PIPELINE" ]; then
    echo "newer build already published"
else
    rm -rf "$dest/$CI_PIPELINE.tmp" "$dest/$CI_PIPELINE"
    cp -R "$work/bundle" "$dest/$CI_PIPELINE.tmp"
    mv "$dest/$CI_PIPELINE.tmp" "$dest/$CI_PIPELINE"
    printf '%s\n' "$CI_PIPELINE" >"$dest/latest.tmp"
    chmod a+r "$dest/latest.tmp"
    mv -f "$dest/latest.tmp" "$dest/latest"
    echo "published build $CI_PIPELINE to $dest"
    # Keep the two newest builds.
    for d in "$dest"/*/; do
        n=$(basename "$d")
        case "$n" in
        '' | *[!0-9]*) continue ;;
        esac
        echo "$n"
    done | sort -rn | tail -n +3 | while read -r n; do
        rm -rf "${dest:?}/$n"
    done
fi

[ "$CI_EVENT" = push ] && exit 0

# GitHub. The token goes to curl through a header file and to git through a
# config file, never through argv.
: "${ZEUGHAUS_GITHUB_TOKEN:?secret ZEUGHAUS_GITHUB_TOKEN is not available to this event}"
hdr="$work/github.hdr"
gitconfig="$work/github.gitconfig"
(
    umask 077
    printf 'Authorization: Bearer %s\n' "$ZEUGHAUS_GITHUB_TOKEN" >"$hdr"
    printf '[http "https://github.com/"]\n\textraHeader = Authorization: Basic %s\n' \
        "$(printf 'x-access-token:%s' "$ZEUGHAUS_GITHUB_TOKEN" | base64 | tr -d '\n')" >"$gitconfig"
)
unset ZEUGHAUS_GITHUB_TOKEN

api="https://api.github.com/repos/$GITHUB_REPO"
gh() {
    curl -fsS -H "@$hdr" -H 'Accept: application/vnd.github+json' \
        -H 'X-GitHub-Api-Version: 2022-11-28' "$@"
}
# The HTTP status of a request whose failure is an answer, not an error.
gh_status() {
    curl -sS -o "$work/response" -w '%{http_code}' -H "@$hdr" \
        -H 'Accept: application/vnd.github+json' \
        -H 'X-GitHub-Api-Version: 2022-11-28' "$@"
}
# A release and its tag; the tag outlives the release on GitHub.
delete_release() {
    gh -X DELETE "$api/releases/$1" >/dev/null
    delete_tag "$2"
}
delete_tag() {
    code=$(gh_status -X DELETE "$api/git/refs/tags/$1")
    case "$code" in
    204 | 404 | 422) ;;
    *)
        echo "deleting tag $1: HTTP $code"
        exit 1
        ;;
    esac
}

if [ "$CI_EVENT" = nightly ]; then
    tag="nightly-$(date -u +%Y-%m-%d)"
    name="$tag"
    prerelease=true
    body="Nightly build $CI_PIPELINE of $CI_SHA."
else
    tag="$CI_REF"
    name="$CI_REF"
    case "$version" in
    *-*) prerelease=true ;;
    *) prerelease=false ;;
    esac
    body=$(awk -v head="## [$version]" '
        substr($0, 1, length(head)) == head { on = 1; next }
        on && substr($0, 1, 4) == "## [" { exit }
        on' CHANGELOG.md)
fi

# The same tag again (a rerun, a second nightly of the day) replaces the
# release. A nightly's tag goes with it, so the new one points at this
# commit; a version tag is the one pushed by hand and stays.
code=$(gh_status "$api/releases/tags/$tag")
case "$code" in
200)
    old_id=$(jq -r .id "$work/response")
    if [ "$CI_EVENT" = nightly ]; then
        delete_release "$old_id" "$tag"
    else
        gh -X DELETE "$api/releases/$old_id" >/dev/null
    fi
    ;;
404) ;;
*)
    echo "looking up release $tag: HTTP $code"
    exit 1
    ;;
esac

# The release's commit has to be on GitHub. Nothing mirrors Forgejo there:
# GitHub has what checkouts pushing to both forges pushed, so a commit pushed
# from anywhere else (an agent's clone) is missing and the release would be
# refused with 422. The tag carries it there; the release then takes the tag.
code=$(gh_status "$api/commits/$CI_SHA")
case "$code" in
200) ;;
404 | 422)
    GIT_TERMINAL_PROMPT=0 git -c "include.path=$gitconfig" push -q \
        "https://github.com/$GITHUB_REPO.git" "$CI_SHA:refs/tags/$tag"
    echo "pushed $CI_SHA to GitHub as $tag"
    ;;
*)
    echo "looking up commit $CI_SHA: HTTP $code"
    exit 1
    ;;
esac

jq -n --arg tag "$tag" --arg sha "$CI_SHA" --arg name "$name" --arg body "$body" \
    --argjson prerelease "$prerelease" \
    '{tag_name: $tag, target_commitish: $sha, name: $name, prerelease: $prerelease, body: $body}' \
    >"$work/release.json"
id=$(gh -X POST --data-binary "@$work/release.json" "$api/releases" | jq -r .id)
echo "created release $tag ($id)"

for f in "$work"/bundle/*; do
    gh -X POST -H 'Content-Type: application/octet-stream' --data-binary "@$f" \
        "https://uploads.github.com/repos/$GITHUB_REPO/releases/$id/assets?name=$(basename "$f")" \
        >/dev/null
    echo "uploaded $(basename "$f")"
done

# Keep the seven newest nightlies.
gh "$api/releases?per_page=100" |
    jq -r '[.[] | select(.tag_name | startswith("nightly-"))] | sort_by(.tag_name) | reverse | .[7:][] | "\(.id) \(.tag_name)"' |
    while read -r old_id old_tag; do
        delete_release "$old_id" "$old_tag"
        echo "pruned $old_tag"
    done
