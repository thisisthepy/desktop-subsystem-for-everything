#!/usr/bin/env bash
# Makes a .deb and an .rpm of the files of a subsystem. A subsystem's build script sources it, fills the
# variables below, and calls make_packages. Everything here is the same for every subsystem; what a package
# is made of, needs and does around its files is the subsystem's.
#
#   package       the package's name
#   version       a release's (0.1.0) or a development build's (0.1.0-dev.7)
#   arch          amd64 or arm64
#   stage         the folder with the files, as they are below /
#   out           the folder the packages go to
#   summary, description, licence (as SPDX writes it)
#   deb_depends, deb_recommends
#                 what the .deb names, with commas; the second may be empty
#   conffiles     the files of /etc that a user may change, one on a line; may be empty
#   rpm_requires  the lines of the .rpm's header that say what it needs
#   rpm_files     the .rpm's list of files
#   after_install, before_upgrade, before_remove, after_remove
#                 commands of sh, run as the administrator; each may be empty. before_upgrade runs before a
#                 newer version's files are put, and before_remove before the files go for good
#
# architecture <arch> sets rpm_arch and machine, the number an ELF file has for the processor.
# oldest_glibc <program>... prints the oldest C library that all of the programs start with.

architecture() {
    case "$1" in
        amd64) rpm_arch=x86_64; machine=62 ;;
        arm64) rpm_arch=aarch64; machine=183 ;;
        *) echo "the architecture is amd64 or arm64, not \"$1\"" >&2; return 1 ;;
    esac
}

is_version() { [[ "$1" =~ ^[0-9]+\.[0-9]+\.[0-9]+(-dev\.[0-9]+)?$ ]]; }

oldest_glibc() {
    local found
    found="$(objdump -T "$@" | grep -o 'GLIBC_[0-9.]*' | sort -uV | tail -n 1 | cut -d_ -f2)"
    [[ -n "$found" ]] || { echo "the programs name no version of the C library" >&2; return 1; }
    echo "$found"
}

make_packages() {
    local homepage=https://github.com/thisisthepy/desktop-subsystem-for-everything
    # A development build is older than the release it leads to: both formats sort "~" before the end.
    local package_version="${version/-dev./~dev.}"
    architecture "$arch"

    # --- The .deb.
    local deb="$out/deb" script
    rm -rf "$deb"
    cp -a "$stage" "$deb"
    install -d "$deb/DEBIAN"
    {
        echo "Package: $package"
        echo "Version: $package_version"
        echo "Architecture: $arch"
        echo "Maintainer: thisisthepy <noreply@github.com>"
        echo "Installed-Size: $(du -sk "$stage" | cut -f1)"
        echo "Depends: $deb_depends"
        [[ -z "$deb_recommends" ]] || echo "Recommends: $deb_recommends"
        echo "Section: otherosfs"
        echo "Priority: optional"
        echo "Homepage: $homepage"
        echo "Description: $summary"
        sed 's/^/ /' <<< "$description"
    } > "$deb/DEBIAN/control"
    [[ -z "$conffiles" ]] || echo "$conffiles" > "$deb/DEBIAN/conffiles"
    [[ -z "$after_install" ]] || printf '#!/bin/sh\nset -e\n%s\n' "$after_install" > "$deb/DEBIAN/postinst"
    # The programs of before are still there: they end what runs from them.
    [[ -z "$before_upgrade$before_remove" ]] \
        || printf '#!/bin/sh\nset -e\nif [ "$1" = remove ]; then\n:\n%s\nelse\n:\n%s\nfi\n' "$before_remove" "$before_upgrade" > "$deb/DEBIAN/prerm"
    [[ -z "$after_remove" ]] \
        || printf '#!/bin/sh\nset -e\nif [ "$1" = remove ] || [ "$1" = purge ]; then\n%s\nfi\n' "$after_remove" > "$deb/DEBIAN/postrm"
    for script in postinst prerm postrm; do
        [[ ! -e "$deb/DEBIAN/$script" ]] || chmod 0755 "$deb/DEBIAN/$script"
    done
    dpkg-deb --root-owner-group --build "$deb" "$out/${package}_${package_version}_${arch}.deb"

    # --- The .rpm.
    local top="$out/rpmbuild"
    rm -rf "$top"
    mkdir -p "$top/SPECS"
    {
        cat <<END
Name:           $package
Version:        $package_version
Release:        1
Summary:        $summary
License:        $licence
URL:            $homepage
$rpm_requires
AutoReqProv:    no
# The programs are as Cargo built them.
%global debug_package %{nil}
%global __os_install_post %{nil}
%global _build_id_links none

%description
$description

%install
mkdir -p %{buildroot}
cp -a $stage/. %{buildroot}/
END
        [[ -z "$before_upgrade" ]] || printf '\n%%pre\nif [ "$1" -ge 2 ]; then\n%s\nfi\n' "$before_upgrade"
        [[ -z "$after_install" ]] || printf '\n%%post\n%s\n' "$after_install"
        [[ -z "$before_remove" ]] || printf '\n%%preun\nif [ "$1" -eq 0 ]; then\n%s\nfi\n' "$before_remove"
        [[ -z "$after_remove" ]] || printf '\n%%postun\nif [ "$1" -eq 0 ]; then\n%s\nfi\n' "$after_remove"
        printf '\n%%files\n%%defattr(-,root,root,-)\n%s\n' "$rpm_files"
    } > "$top/SPECS/$package.spec"
    rpmbuild --define "_topdir $top" --target "$rpm_arch" -bb "$top/SPECS/$package.spec"
    cp "$top/RPMS/$rpm_arch/"*.rpm "$out/"
    ls -l "$out"/*.deb "$out"/*.rpm
}
