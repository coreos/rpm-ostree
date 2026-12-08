#!/bin/bash
# SPDX-License-Identifier: Apache-2.0 OR MIT
# Verify container build flows
set -euo pipefail

examples=(tailscale replace-kernel)
set -x

workdir=${PWD}
for example in "${examples[@]}"; do
    cd coreos-layering-examples/${example}
    # Inject our code
    tar xvf ${workdir}/install.tar
    sed -ie 's,^\(FROM .*\),\1\nADD usr/ /usr/,' Containerfile
    # The examples predate bootc: FCOS images no longer carry an ostree repo,
    # so `ostree container commit` fails there; lint like docs/container.md.
    sed -i 's,ostree container commit,bootc container lint,' Containerfile
    git diff

    # Our built binaries are using testing-devel, which might be a different
    # Fedora major version for example
    podman build --from quay.io/fedora/fedora-coreos:stable -t localhost/fcos-$example .
    cd ${workdir}
done

echo ok container image integration
