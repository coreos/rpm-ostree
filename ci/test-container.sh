#!/bin/bash
# SPDX-License-Identifier: Apache-2.0 OR MIT
set -xeuo pipefail

fatal() {
    echo "$@" 1>&2
    exit 1
}

versionid=$(. /usr/lib/os-release && echo $VERSION_ID)

# Test overrides
# These packages must be different from what's currently in the image.
# Builds should be tagged in coreos-pool or f${N}-updates to avoid Koji GC.
ignition_url_suffix=2.17.0/4.fc40/x86_64/ignition-2.17.0-4.fc40."$(arch)".rpm
case $versionid in
  45)
    # ignition-2.27.0-2.fc45 (f45 and coreos-pool, different from image's -3)
    # kernel-7.3.3-300.fc45 (f45-updates and coreos-pool, different from image's 7.3.4)
    koji_ignition_url="https://koji.fedoraproject.org/koji/buildinfo?buildID=3092640"
    koji_kernel_url="https://koji.fedoraproject.org/koji/buildinfo?buildID=3136448"
    kver=7.3.3
    krev=300
    ;;
  44)
    # ignition-2.26.0-2.fc44 (coreos-pool, different from image's -4)
    # kernel-7.0.10-200.fc44 (coreos-pool, different from image's -201)
    koji_ignition_url="https://koji.fedoraproject.org/koji/buildinfo?buildID=2948525"
    koji_kernel_url="https://koji.fedoraproject.org/koji/buildinfo?buildID=3001196"
    kver=7.0.10
    krev=200
    ;;
  *) fatal "Unsupported Fedora version: $versionid";;
esac
IGNITION_URL=https://kojipkgs.fedoraproject.org//packages/ignition/$ignition_url_suffix

repodir=/usr/lib/coreos-assembler/tests/kola/rpm-ostree/destructive/data/rpm-repos/

cat >/etc/yum.repos.d/libtest.repo <<EOF
[libtest]
name=libtest repo
baseurl=file://${repodir}/0
gpgcheck=0
enabled=1
EOF

# Verify container flow
if rpm-ostree status 2>err.txt; then
    fatal "status in container"
fi
if ! grep -qe "error.*This system was not booted via libostree" err.txt; then
    cat err.txt
    fatal "did not find expected error"
fi

# This does nothing, just verifies the experimental CLI works.
rpm-ostree experimental stub >out.txt
grep 'Did nothing successfully' out.txt && rm out.txt

rpm-ostree install testdaemon
grep -qF 'u testdaemon-user' /usr/lib/sysusers.d/35-rpmostree-pkg-user-testdaemon-user.conf
grep -qF 'g testdaemon-group' /usr/lib/sysusers.d/30-rpmostree-pkg-group-testdaemon-group.conf

origindir=/etc/rpm-ostree/origin.d
mkdir -p "${origindir}"
cat > "${origindir}/clienterror.yaml" << 'EOF'
base-refspec: "foo/x86_64/bar"
EOF
if rpm-ostree ex rebuild 2>err.txt; then
   fatal "did rebuild with base-refspec"
fi

# Test the no-op rebuild path
rm "${origindir}/clienterror.yaml"
rpm-ostree ex rebuild

# test kernel installs *before* enabling cliwrap
rpm-ostree override replace $koji_kernel_url
# test that the new initramfs was generated
test -f /usr/lib/modules/${kver}-${krev}.fc${versionid}.x86_64/initramfs.img

# The initramfs must be installed even if $TMPDIR is on another filesystem than
# /usr, e.g. with a tmpfs on /tmp in a container build
kdir=/usr/lib/modules/${kver}-${krev}.fc${versionid}.x86_64
rm "$kdir/initramfs.img"
# dracut's own scratch space is large; keep that on disk
echo 'tmpdir=/var/tmp' > /etc/dracut.conf.d/99-test-tmpdir.conf
rc=0
TMPDIR=/dev/shm KERNEL_INSTALL_LAYOUT=ostree \
    rpm-ostree kernel-install add "${kver}-${krev}.fc${versionid}.x86_64" || rc=$?
# 77 tells kernel-install to skip the remaining plugins
test $rc = 77
test -f "$kdir/initramfs.img"
rm /etc/dracut.conf.d/99-test-tmpdir.conf

# test treefile-apply
# do it before cliwrap because we want real dnf
if rpm -q ltrace vim-enhanced; then
  fatal "ltrace and/or vim-enhanced exist"
fi
vim_vr=$(rpm -q vim-minimal --qf '%{version}-%{release}')
cat > /tmp/treefile.yaml << EOF
packages:
  - ltrace
  # a split base/layered version-locked package
  - vim-enhanced
# also test repo enablement but using variables so we don't have to rewrite a
# new treefile each time
conditional-include:
  - if: addrepos == "disable"
    include:
      repos: []
  - if: addrepos == "enable"
    include:
      repos: [fedora-cisco-openh264]
      packages: [openh264-devel]
EOF
# setting `repos` to empty list; should fail
if rpm-ostree experimental compose treefile-apply /tmp/treefile.yaml --var addrepos=disable; then
  fatal "installed packages without enabled repos?"
fi
if rpm -q ltrace; then fatal "ltrace installed"; fi
if rpm -q vim-enhanced-"$vim_vr"; then fatal "vim-enhanced installed"; fi
# not setting repos; default enablement
rpm-ostree experimental compose treefile-apply /tmp/treefile.yaml --var addrepos=
rpm -q ltrace vim-enhanced-"$vim_vr"
# setting repos; only those repos enabled
rpm-ostree experimental compose treefile-apply /tmp/treefile.yaml --var addrepos=enable
rpm -q openh264-devel

rpm-ostree cliwrap install-to-root /

# Test a critical path package
yum -y install cowsay && yum clean all
cowsay "It worked"
test '!' -d /var/cache/rpm-ostree

rpm -e cowsay
if rpm -q cowsay; then fatal "failed to remove cowsay"; fi

# test replacement by URL
rpm-ostree override replace $IGNITION_URL
rpm-ostree override remove ignition
# test local RPM install
curl -Lo ignition.rpm $IGNITION_URL
rpm-ostree install ignition.rpm
rpm -q ignition

# And verify it's uninstalled
dnf -y uninstall kexec-tools kdump-utils makedumpfile
if rpm -q kexec-tools; then fatal "failed to remove kexec-tools"; fi

# test replacement by Koji URL
rpm-ostree override replace $koji_ignition_url |& tee out.txt
n_downloaded=$(grep Downloading out.txt | wc -l)
if [[ $n_downloaded -lt 1 ]]; then
  fatal "Expected at least 1 'Downloading', but got $n_downloaded"
fi

(cd /etc/yum.repos.d/ && curl -LO https://raw.githubusercontent.com/coreos/fedora-coreos-config/testing-devel/fedora-coreos-pool.repo)
(cd /etc/yum.repos.d/ && curl -LO https://raw.githubusercontent.com/coreos/fedora-coreos-config/testing-devel/ci/continuous/fcos-continuous.repo)

# test repo override by pkgname, and also test --install
if rpm -q strace; then
  echo "strace should not be installed"; exit 1
fi
rpm-ostree override replace --install strace --experimental \
  --from repo=copr:copr.fedorainfracloud.org:group_CoreOS:continuous \
  afterburn \
  afterburn-dracut
rpm -q strace

# the continuous build's version has the git rev, prefixed with g
rpm -q afterburn | grep g
rpm -q afterburn-dracut | grep g

# test --enablerepo --disablerepo --releasever
# Use the current releasever's repo to avoid cross-version file conflicts
# (e.g. tmux from fc40 conflicts with bash-completion from fc44)
rpm-ostree --disablerepo="*" \
    --enablerepo=fedora install tmux
rpm -q tmux

# test skipping cliwraps
export RPMOSTREE_CLIWRAP_SKIP=1
if yum swap foo 2>err.txt; then
    fatal "skipping cliwrap"
fi
if ! grep -qe "error: No such file or directory" err.txt; then
    cat err.txt
    fatal "did not find expected error when skipping CLI wraps."
fi

echo ok
