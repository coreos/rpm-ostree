#!/bin/bash
# Helpers for the automated release workflows (.github/workflows/scheduled-release.yml
# and release.yml); see docs/RELEASE.md.
set -euo pipefail

top=$(git rev-parse --show-toplevel)
configure_ac=${top}/configure.ac
spec=${top}/packaging/rpm-ostree.spec

# A Markdown code fence
fence='```'

fatal() {
    echo "error: $*" >&2
    exit 1
}

m4_value() {
    sed -ne "s/^m4_define(\[$1\], \[\([0-9]*\)\])$/\1/p" "${configure_ac}"
}

# Print the version from configure.ac, checking that the spec file agrees.
version() {
    local year rel spec_version
    year=$(m4_value year_version)
    rel=$(m4_value release_version)
    [[ -n ${year} && -n ${rel} ]] || fatal "no year_version/release_version in ${configure_ac}"
    spec_version=$(sed -ne 's/^Version: *//p' "${spec}")
    test "${spec_version}" = "${year}.${rel}" ||
        fatal "${spec} has Version ${spec_version}, but configure.ac has ${year}.${rel}"
    echo "${year}.${rel}"
}

# Bump to the next version and print it: the first release in a new (UTC) year
# is YEAR.1, otherwise release_version is incremented. YEAR defaults to the
# current year.
bump() {
    local year=${1:-$(date -u +%Y)} cur next
    [[ ${year} =~ ^[1-9][0-9]{3}$ ]] || fatal "invalid year: ${year}"
    cur=$(version)
    if ((year > ${cur%.*})); then
        next=${year}.1
    elif ((year == ${cur%.*})); then
        next=${cur%.*}.$((${cur#*.} + 1))
    else
        fatal "year ${year} is before year_version ${cur%.*}"
    fi
    sed -i -e "s/^\(m4_define(\[year_version\], \[\)[0-9]*\])$/\1${next%.*}])/" \
        -e "s/^\(m4_define(\[release_version\], \[\)[0-9]*\])$/\1${next#*.}])/" "${configure_ac}"
    sed -i -e "s/^Version: .*/Version: ${next}/" -e "s/^Release: .*/Release: 1%{?dist}/" "${spec}"
    test "$(version)" = "${next}" || fatal "failed to update the version to ${next}"
    echo "${next}"
}

# Print the tag before REV and the shortlog since it, without dependabot's commits.
prev_tag() {
    git describe --tags --abbrev=0 --match 'v[0-9]*' "$1^"
}
shortlog() {
    local prev
    prev=$(prev_tag "$1")
    git shortlog --no-merges --perl-regexp --author='^(?!dependabot)' "${prev}..$1"
}

# Create the signed tag vVERSION at HEAD, unless it exists. The workflow
# pushes it, so that only that step needs credentials.
tag() {
    local tag=v$1 tagged log
    if tagged=$(git rev-parse -q --verify "refs/tags/${tag}^{commit}"); then
        test "${tagged}" = "$(git rev-parse HEAD)" || fatal "${tag} exists, but points to ${tagged}, not HEAD"
        echo "Tag ${tag} already exists"
        return
    fi
    log=$(shortlog HEAD)
    git tag -s --cleanup=whitespace -F - "${tag}" <<EOF
${tag}

${fence}
${log}
${fence}
EOF
}

# Create a draft GitHub release for vVERSION with TARBALL attached and the
# shortlog as its body. If a draft already exists, only replace its tarball;
# a published release is left alone.
draft() {
    local tag=v$1 tarball=$2 found log prev
    if found=$(gh release view "${tag}" --json isDraft --jq .isDraft 2>&1); then
        if test "${found}" = true; then
            gh release upload --clobber "${tag}" "${tarball}"
        else
            echo "Release ${tag} is already published; leaving it alone"
        fi
        return
    fi
    test "${found}" = "release not found" || fatal "failed to look up release ${tag}: ${found}"
    log=$(shortlog "${tag}")
    prev=$(prev_tag "${tag}")
    gh release create "${tag}" --draft --verify-tag --title "${tag}" --notes-file - "${tarball}" <<EOF
TODO: Write the release notes (see previous releases), then publish to trigger Packit.

## Shortlog

${fence}
${log}
${fence}

**Full Changelog**: ${GITHUB_SERVER_URL:-https://github.com}/${GH_REPO:?}/compare/${prev}...${tag}
EOF
}

cmd=${1:-}
case "${cmd}" in
version | bump | shortlog | tag | draft)
    shift
    "${cmd}" "$@"
    ;;
*) fatal "usage: $0 version | bump [YEAR] | shortlog REV | tag VERSION | draft VERSION TARBALL" ;;
esac
