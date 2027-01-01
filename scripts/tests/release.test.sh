#!/usr/bin/env bash
# The release of DSX (.github/workflows/release.yml and .github/scripts/release): what may publish
# one, which files it has, that each says the version, and that it publishes nothing incomplete.
# No requirement names the release, but for what `dsl update` does without a key (l_fr17).
set -euo pipefail

cd "$(dirname "${BASH_SOURCE[0]}")/../.."
scripts=.github/scripts/release
workflow=.github/workflows/release.yml
work="$(mktemp -d)"
trap 'rm -rf "$work"' EXIT

fail() {
    echo "release.test.sh: $*" >&2
    exit 1
}
# Runs a command that has to fail, and has its words in $said.
refused() {
    if said="$("$@" 2>&1)"; then fail "it did not refuse: $*"; fi
}

the_branch_decides() {
    local branch ref
    for branch in preview release; do
        [[ "$(bash $scripts/release-branch-channel.sh refs/heads/$branch 0.0.1 prerelease)" == prerelease ]] \
            || fail "$branch does not publish 0.0.1 as a pre-release"
        refused bash $scripts/release-branch-channel.sh refs/heads/$branch 0.0.1 stable
    done
    for ref in refs/heads/main refs/heads/develop refs/heads/feat/x refs/tags/v0.0.1 refs/pull/1/merge; do
        refused bash $scripts/release-branch-channel.sh "$ref" 0.0.1 prerelease
        [[ -n "$said" ]] || fail "$ref is refused without a word"
    done
}

the_version_follows_the_last_one() {
    local check="$scripts/check-release-version.sh"
    bash $check check 0.0.1 prerelease < /dev/null > /dev/null || fail "0.0.1 cannot be the first release"
    refused bash $check check 0.0.1 prerelease <<< v0.0.1
    bash $check check 0.0.1 prerelease --replace <<< v0.0.1 > /dev/null || fail "0.0.1 cannot be replaced"
    bash $check check 0.0.2 prerelease <<< v0.0.1 > /dev/null || fail "0.0.2 cannot follow 0.0.1"
    refused bash $check check 0.0.1-dev.3 prerelease < /dev/null
}

only_the_official_repository_publishes() {
    GITHUB_REPOSITORY=thisisthepy/desktop-subsystem-for-everything bash $scripts/official-repository.sh --require > /dev/null
    refused env GITHUB_REPOSITORY=someone/desktop-subsystem-for-everything bash $scripts/official-repository.sh --require
}

# Programs that read a package, for files whose text is the version it says.
readers() {
    mkdir -p "$work/bin"
    printf '#!/usr/bin/env bash\necho FileVersion\necho ProductVersion\ncat "${@: -1}"\n' > "$work/bin/strings"
    printf '#!/usr/bin/env bash\ncat "$2"\n' > "$work/bin/dpkg-deb"
    printf '#!/usr/bin/env bash\ncat "${@: -1}"\n' > "$work/bin/rpm"
    printf '#!/usr/bin/env bash\necho "    <pkg-ref id=\\"org.thisisthepy.dsl\\" version=\\"$(cat "$2")\\" onConclusion=\\"none\\">"\n' > "$work/bin/bsdtar"
    chmod +x "$work"/bin/*
    PATH="$work/bin:$PATH"
}

# The artifacts of an Installer build, as release.yml downloads them.
artifacts() {
    local from="$1" arch
    mkdir -p "$from"/dsl-{windows-{x64,arm64},linux-{amd64,arm64},macos-arm64,linux-{amd64,arm64}-glibc-source}
    for arch in x64 arm64; do echo 0.0.1 > "$from/dsl-windows-$arch/setup-0.0.1-$arch.exe"; done
    for arch in amd64 arm64; do
        echo 0.0.1 > "$from/dsl-linux-$arch/desktop-subsystem-for-linux_0.0.1_$arch.deb"
        echo source > "$from/dsl-linux-$arch-glibc-source/glibc_2.39.dsc"
    done
    echo 0.0.1 > "$from/dsl-linux-amd64/desktop-subsystem-for-linux-0.0.1-1.x86_64.rpm"
    echo 0.0.1 > "$from/dsl-linux-arm64/desktop-subsystem-for-linux-0.0.1-1.aarch64.rpm"
    echo 0.0.1 > "$from/dsl-macos-arm64/dsl-0.0.1-macos-arm64.pkg"
    for arch in dsl-kernel-source-{x86_64,arm64,arm64-macos} dsg-kernel-source-x86_64; do
        mkdir -p "$from/$arch"
        echo source > "$from/$arch/kernel-source.tar.gz"
    done
    mkdir -p "$from"/{dsw-windows-x64,dsg-windows-x64,dsg-linux-amd64,dsg-linux-amd64-glibc-source}
    for arch in dsw dsg; do echo 0.0.1 > "$from/$arch-windows-x64/$arch-setup-0.0.1-x64.exe"; done
    echo 0.0.1 > "$from/dsg-linux-amd64/dsg_0.0.1_amd64.deb"
    echo 0.0.1 > "$from/dsg-linux-amd64/dsg-0.0.1-1.x86_64.rpm"
    echo source > "$from/dsg-linux-amd64-glibc-source/glibc_2.39.dsc"
}

a_release_has_every_file_and_no_other() {
    local all="windows-x64 windows-arm64 linux-x64 linux-arm64 macos-arm64 dsw-windows-x64 dsg-windows-x64 dsg-linux-x64" hosts out file names
    artifacts "$work/artifacts"
    for hosts in "" "$all"; do
        out="$work/out"
        rm -rf "$out"
        bash $scripts/assets.sh gather --version 0.0.1 ${hosts:+--hosts "$hosts"} "$work/artifacts" "$out"
        bash $scripts/assets.sh check --version 0.0.1 ${hosts:+--hosts "$hosts"} "$out" > /dev/null
        diff <(bash $scripts/assets.sh names --version 0.0.1 ${hosts:+--hosts "$hosts"} | sort) <(ls "$out" | sort) \
            || fail "the files are not those that were named"
    done
    # Every subsystem has an installer, for each host that its kernel starts on.
    names="$(bash $scripts/assets.sh names --version 0.0.1)"
    for file in DSW-v0.0.1-win-x64-setup.exe DSG-v0.0.1-win-x64-setup.exe DSG-v0.0.1-linux-x64.{deb,rpm} \
        DSG-v0.0.1-kernel-source-x64.tar.gz DSG-v0.0.1-glibc-source-x64.tar DSL-v0.0.1-win-x64-setup.exe; do
        grep -qxF "$file" <<< "$names" || fail "a release has no $file"
    done
    refused bash $scripts/assets.sh names --version 0.0.1 --hosts dsw-linux-x64
    out="$work/out"
    rm -rf "$out"
    bash $scripts/assets.sh gather --version 0.0.1 "$work/artifacts" "$out"
    bash $scripts/assets.sh sums --version 0.0.1 "$out" > /dev/null
    (cd "$out" && sha256sum --quiet -c SHA256SUMS.txt) || fail "the checksums are not those of the files"
    [[ "$(wc -l < "$out/SHA256SUMS.txt")" == "$(bash $scripts/assets.sh names --version 0.0.1 | wc -l)" ]] \
        || fail "SHA256SUMS.txt does not have every file"
    bash $scripts/assets.sh check --version 0.0.1 "$out" > /dev/null || fail "the checksums are taken for a wrong file"

    echo 0.0.1-dev.7 > "$out/DSL-v0.0.1-win-x64-setup.exe"
    echo 0.0.2 > "$out/DSL-v0.0.1-linux-x64.deb"
    echo 0.0.2 > "$out/DSW-v0.0.1-win-x64-setup.exe"
    rm "$out/DSL-v0.0.1-kernel-source-arm64.tar.gz"
    : > "$out/DSL-v0.0.1-linux-arm64.rpm"
    echo other > "$out/other.txt"
    refused bash $scripts/assets.sh check --version 0.0.1 "$out"
    for file in DSL-v0.0.1-win-x64-setup.exe DSL-v0.0.1-linux-x64.deb DSW-v0.0.1-win-x64-setup.exe DSL-v0.0.1-kernel-source-arm64.tar.gz \
        DSL-v0.0.1-linux-arm64.rpm other.txt; do
        [[ "$said" == *"$file"* ]] || fail "the check does not name $file"
    done
    for file in dsl-linux-arm64-glibc-source/glibc_2.39.dsc dsl-kernel-source-x86_64/kernel-source.tar.gz \
        dsl-windows-x64/setup-0.0.1-x64.exe dsw-windows-x64/dsw-setup-0.0.1-x64.exe \
        dsg-kernel-source-x86_64/kernel-source.tar.gz dsg-linux-amd64/dsg_0.0.1_amd64.deb; do
        rm "$work/artifacts/$file"
        refused bash $scripts/assets.sh gather --version 0.0.1 "$work/artifacts" "$work/again"
        [[ "$said" == *"${file%%/*}"* ]] || fail "a release without $file does not name its artifact"
        mkdir -p "$work/artifacts/${file%%/*}"
        echo source > "$work/artifacts/$file"
    done
}

# The release takes the artifacts that the names are from, and the build makes each of them.
every_artifact_is_downloaded() {
    grep -qF 'pattern: ds{l,w,g}-{windows,linux,macos,kernel-source}-*' "$workflow" || fail "the release downloads other artifacts"
    local name
    for name in "$work"/artifacts/*; do
        name="$(basename "$name")"
        case "$name" in
            ds[lwg]-windows-* | ds[lwg]-linux-* | ds[lwg]-macos-* | ds[lwg]-kernel-source-*) ;;
            *) fail "the release does not download $name" ;;
        esac
    done
}

the_notes_are_the_changelogs() {
    local log="$work/CHANGELOG.md" notes
    printf '# Changelog\n\n## v0.0.2 (2027-01-02)\n\nLater.\n\n## v0.0.1 (2027-01-01)\n\nThe first.\n\n### More\n- one\n\n## v0.0.0 (2026-01-01)\n\nOld.\n' > "$log"
    [[ "$(bash $scripts/release-notes.sh section 0.0.1 "$log")" == $'The first.\n\n### More\n- one' ]] \
        || fail "the section is not the version's: $(bash $scripts/release-notes.sh section 0.0.1 "$log")"
    refused bash $scripts/release-notes.sh section 0.0.3 "$log"
    printf '## v0.0.1 (draft)\n\nThe first.\n' > "$work/draft.md"
    refused bash $scripts/release-notes.sh section 0.0.1 "$work/draft.md"
    [[ "$said" == *draft* ]] || fail "a draft is refused for another reason: $said"
    printf '## v0.0.1 (2027-01-01)\n\n## v0.0.0 (2026-01-01)\n\nOld.\n' > "$work/empty.md"
    refused bash $scripts/release-notes.sh section 0.0.1 "$work/empty.md"

    notes="$(bash $scripts/release-notes.sh notes 0.0.1 "$log" "$work/out")"
    for file in $(bash $scripts/assets.sh names --version 0.0.1); do
        [[ ! -f "$work/out/$file" || "$notes" == *"$file"* ]] || fail "the notes do not name $file"
    done
    [[ "$notes" != *kernel-source-arm64* ]] || fail "the notes name a file that is not there"
    for words in "The first." "not signed" "does not update itself" "no app runs yet" dsw-kernel dsg-kernel \
        "Apple Public Source License 2.0" \
        "WinFsp - Windows File System Proxy, Copyright (C) Bill Zissimopoulos" "winfsp/tree/v"; do
        [[ "$notes" == *"$words"* ]] || fail "the notes do not say \"$words\""
    done
}

the_changelog_has_a_section() {
    grep -q '^## v0\.0\.1 (' CHANGELOG.md || fail "CHANGELOG.md has no section of 0.0.1"
}

nothing_but_a_hand_starts_a_release() {
    local on
    on="$(sed -n '/^on:/,/^concurrency:/p' "$workflow" | grep -E '^  [a-z_]+:')"
    [[ "$on" == "  workflow_dispatch:" ]] || fail "a release is started by: $on"
    # No other workflow makes one.
    [[ "$(grep -l 'gh release create' .github/workflows/*.yml)" == "$workflow" ]] || fail "another workflow makes a release"
    grep -q 'needs: \[channel, updates\]$' "$workflow" || fail "the build does not wait for the check of the branch"
}

# The key of the lists of releases is the owner's secret. Without it a release has no list, says so,
# and its builds take none; with it each setup file of DSL has a list of the name DSL asks for.
l_fr17_without_a_key_no_list_is_written_and_it_is_said() {
    local lists=$scripts/program-lists.sh tool="$work/bin/dsx-release" out="$work/lists" said kind
    # It stands for the core's program, whose own tests say what it writes.
    printf '%s\n' '#!/usr/bin/env bash' 'if [ "$1" = public-key ]; then echo "public-of-$DSX_RELEASE_SIGNING_KEY"; exit; fi' \
        'echo "{\"version\": \"$2\", \"url\": \"$3\"}" > "$5"; echo signed > "$5.sig"' > "$tool"
    chmod +x "$tool"

    said="$(env -u DSX_RELEASE_SIGNING_KEY GITHUB_OUTPUT="$work/outputs" bash $lists keys "$tool")"
    [[ "$said" == *"does not update itself"* && "$said" == *DSX_RELEASE_SIGNING_KEY* ]] \
        || fail "a release without the key does not say so: $said"
    [[ "$(cat "$work/outputs")" == $'keys=\nlists=' ]] || fail "a release without the key has: $(cat "$work/outputs")"
    refused env -u DSX_RELEASE_SIGNING_KEY bash $lists write "$tool" 0.0.1 prerelease "$work/out" "$out"
    [[ "$said" == *DSX_RELEASE_SIGNING_KEY* && ! -e "$out" ]] || fail "a list is written without the key: $said"
    refused env DSX_RELEASE_SIGNING_KEY=k DSL_UPDATE_KEYS=public-of-another \
        bash $lists write "$tool" 0.0.1 prerelease "$work/out" "$out"

    rm "$work/outputs"
    DSX_RELEASE_SIGNING_KEY=k GITHUB_OUTPUT="$work/outputs" bash $lists keys "$tool"
    grep -qx 'keys=public-of-k' "$work/outputs" && grep -qx 'lists=https://github.com/.*/releases/download/dsl-updates/' "$work/outputs" \
        || fail "a release with the key has: $(cat "$work/outputs")"

    rm -rf "$work/whole"
    bash $scripts/assets.sh gather --version 0.0.1 "$work/artifacts" "$work/whole"
    DSX_RELEASE_SIGNING_KEY=k DSL_UPDATE_KEYS=public-of-k bash $lists write "$tool" 0.0.1 prerelease "$work/whole" "$out" > /dev/null
    for kind in windows-x64 windows-arm64 linux-x64-deb linux-x64-rpm linux-arm64-deb linux-arm64-rpm macos-arm64; do
        [[ -f "$out/program-prerelease-$kind.json" && -f "$out/program-prerelease-$kind.json.sig" ]] \
            || fail "there is no list for $kind"
        grep -qF "\"$kind\"" subsystems/dsl/host/core/src/update.*.rs || fail "DSL does not ask for $kind"
    done
    [[ "$(ls "$out" | wc -l)" == 14 ]] || fail "there are other lists: $(ls "$out")"
    grep -qF '/releases/download/v0.0.1/DSL-v0.0.1-linux-arm64.rpm' "$out/program-prerelease-linux-arm64-rpm.json" \
        || fail "a list does not name its file"

    # Only the job that reads the public half and the one that signs see the secret, and no build does.
    [[ "$(grep -c 'DSX_RELEASE_SIGNING_KEY: ' "$workflow")" == 2 ]] || fail "the key is given to other steps"
    if grep -n 'secrets\.' .github/workflows/build-installers.yml; then fail "a build takes a secret"; fi

    grep -q 'names no list of releases' subsystems/dsl/host/core/src/update.rs || fail "the notes quote dsl update wrongly"
    grep -q 'names no list of releases' $scripts/release-notes.sh || fail "the notes do not say what dsl update says"
    said="$(bash $scripts/release-notes.sh notes 0.0.1 "$work/CHANGELOG.md" "$work/out" --updates)"
    [[ "$said" == *"DSL updates itself"* && "$said" != *"does not update itself"* && "$said" == *"## Sources"* ]] \
        || fail "the notes of a release with lists: $said"
    [[ "$(grep -cF "if (\$env:VERSION -match '-dev\\.') {" .github/workflows/build-installers.yml)" \
        == "$(grep -c New-SelfSignedCertificate .github/workflows/build-installers.yml)" ]] \
        || fail "a release is signed with the certificate of a test"
}

# The lists go up with their signatures, and one that names a higher version stays. `gh` stands for the
# release "dsl-updates": its files are those of a folder.
l_fr17_lists_go_up_with_their_signatures_and_a_higher_version_stays() {
    local lists=$scripts/program-lists.sh there="$work/there" new="$work/new-lists" file version
    export GH_THERE="$there"
    cat > "$work/bin/gh" <<'END'
#!/usr/bin/env bash
case "$1 $2" in
    "release view") [[ -d "$GH_THERE" ]] || exit 1; [[ "$4" != --json ]] || ls "$GH_THERE" ;;
    "release create") mkdir "$GH_THERE" ;;
    "release download") cp "$GH_THERE/$5" "$7/" ;;
    "release upload") cp "$4" "$5" "$GH_THERE/" ;;
    *) exit 2 ;;
esac
END
    chmod +x "$work/bin/gh"
    publishes() {
        rm -rf "$new"
        mkdir "$new"
        for file in "$@"; do
            version="${file#*=}"
            printf '{\n  "version": "%s"\n}\n' "$version" > "$new/program-${file%%=*}.json"
            echo "signed $version" > "$new/program-${file%%=*}.json.sig"
        done
        env GITHUB_SHA=abc GITHUB_REPOSITORY=thisisthepy/desktop-subsystem-for-everything \
            bash $lists publish "$new" > /dev/null
    }
    publishes prerelease-windows-x64=0.0.9 stable-windows-x64=1.0.0
    publishes prerelease-windows-x64=0.0.10 stable-windows-x64=0.9.0
    for file in prerelease-windows-x64=0.0.10 stable-windows-x64=1.0.0; do
        version="${file#*=}"
        grep -qF "\"$version\"" "$there/program-${file%%=*}.json" || fail "the list is not of $version: $(cat "$there/program-${file%%=*}.json")"
        [[ "$(cat "$there/program-${file%%=*}.json.sig")" == "signed $version" ]] || fail "the signature of $file is another list's"
    done
    # One without its signature, and what a fork builds, do not go up.
    echo '{ "version": "0.0.11" }' > "$new/program-prerelease-windows-x64.json"
    rm "$new"/*.sig
    refused env GITHUB_REPOSITORY=thisisthepy/desktop-subsystem-for-everything GITHUB_SHA=abc bash $lists publish "$new"
    refused env GITHUB_REPOSITORY=someone/desktop-subsystem-for-everything GITHUB_SHA=abc bash $lists publish "$new"
    grep -qF '"0.0.10"' "$there/program-prerelease-windows-x64.json" || fail "a list without its signature went up"
    # That release's own tag is no version of DSX, so it does not decide what comes next.
    printf 'dsl-updates\nv0.0.1\n' | bash $scripts/check-release-version.sh check 0.0.2 prerelease > /dev/null \
        || fail "the release of the lists is taken for a version"
}

# The Installer test asks DSL for the version that its list names, and the list is written by the
# program that writes those of a release: over several lines, with a blank after each colon.
l_fr17_the_installer_test_reads_the_version_of_a_list_as_it_is_written() {
    local folder="$work/listed" said
    mkdir -p "$folder"
    printf '{\n  "format": 1,\n  "version": "0.1.1-dev.31",\n  "setup": {\n    "size": 1\n  }\n}\n' \
        > "$folder/program-prerelease-linux-x64-deb.json"
    said="$(. .github/scripts/installer/installed.sh && listed_version "$folder")"
    [[ "$said" == 0.1.1-dev.31 ]] || fail "the Installer test reads this as the version: $said"
}

# A script that makes a package ends at an option it does not know, which for macOS shows only when a
# runner with macOS is there. So the options of each call are looked up in the script it calls.
x_fr11_a_package_script_knows_every_option_it_is_called_with() {
    local script option calls
    for script in subsystems/dsl/host/packaging/{macos/build-package,linux/build-packages}.sh; do
        # A call is the line with the script's name and those after it, as long as a line ends in "\\".
        calls="$(awk -v name="${script##*/packaging/}" 'index($0, name) { on = 1 } on { print } !/\\$/ { on = 0 }' \
            .github/workflows/build-installers.yml)"
        [[ "$calls" == *--first-files* ]] || fail "no call of $script was found"
        for option in $(grep -oE -- ' --[a-z-]+' <<< "$calls" | sort -u); do
            grep -qE -- "^ *$option\)" "$script" || fail "$script is called with $option, which it does not know"
        done
    done
}

readers
for test in the_branch_decides the_version_follows_the_last_one only_the_official_repository_publishes \
    a_release_has_every_file_and_no_other every_artifact_is_downloaded the_notes_are_the_changelogs the_changelog_has_a_section \
    nothing_but_a_hand_starts_a_release l_fr17_without_a_key_no_list_is_written_and_it_is_said \
    l_fr17_lists_go_up_with_their_signatures_and_a_higher_version_stays \
    l_fr17_the_installer_test_reads_the_version_of_a_list_as_it_is_written \
    x_fr11_a_package_script_knows_every_option_it_is_called_with; do
    "$test"
    echo "ok    $test"
done
