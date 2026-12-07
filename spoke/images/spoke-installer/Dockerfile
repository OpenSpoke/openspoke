# OpenSpoke spoke installer
#
# Carries kubectl plus the whole spoke manifest set, so that installing a
# spoke into a cluster needs nothing from that cluster except a reachable
# kube-apiserver. No GitOps controller, no Fleet, no agent.
#
# The build context holds two things: manifests/ (the spoke manifest set,
# spoke/kubernetes/template adjusted for the target environment) and
# install.sh (this directory's install.sh). The hub installer's spoke stage
# prepares that context and builds the image inside the cluster.
#
FROM alpine:3.22

# Anything starting with "stable" is resolved from the matching channel file
# at build time; anything else is used literally (e.g. v1.35.4).
#
# Pinned to the 1.35 channel on purpose. kubectl is supported one minor
# version either side of the API server, so a 1.35 kubectl covers clusters
# on v1.34 to v1.36. Plain "stable" can resolve to a version several minors
# ahead of the cluster and outside the supported skew. The hub installer
# replaces this with the cluster's own minor version.
#
# Either way the published image is itself pinned by digest, which is what
# the installer's integrity rests on.
ARG KUBECTL_VERSION=stable-1.35

RUN set -eux; \
    apk add --no-cache ca-certificates bash; \
    apk add --no-cache --virtual .fetch curl; \
    case "${KUBECTL_VERSION}" in \
      stable*) ver="$(curl -fsSL "https://dl.k8s.io/release/${KUBECTL_VERSION}.txt")" ;; \
      *)       ver="${KUBECTL_VERSION}" ;; \
    esac; \
    echo "kubectl version: ${ver}"; \
    curl -fsSLo /usr/local/bin/kubectl \
      "https://dl.k8s.io/release/${ver}/bin/linux/amd64/kubectl"; \
    chmod 0755 /usr/local/bin/kubectl; \
    kubectl version --client=true; \
    apk del .fetch

COPY manifests/ /manifests/
COPY install.sh /usr/local/bin/install.sh

RUN set -eux; \
    chmod 0755 /usr/local/bin/install.sh; \
    \
    # fleet.yaml files are Fleet metadata, not Kubernetes resources. Of the 45
    # manifest files, 40 carry a "kind:" and these 5 do not, so kubectl apply
    # would fail on them. Drop them from the image.
    find /manifests -name fleet.yaml -delete; \
    test "$(find /manifests -name fleet.yaml | wc -l)" = "0"; \
    \
    # Every remaining file must be a Kubernetes resource. Fail the build if a
    # new one without a kind: ever lands here.
    for f in $(find /manifests -name '*.yaml'); do \
      grep -q '^kind:' "$f" || { echo "no kind: in $f"; exit 1; }; \
    done; \
    \
    # mcp-spoke.yaml holds two documents: the ServiceAccount, and a
    # ClusterRoleBinding to cluster-admin that exists only so that
    # fleet_agent_install can install a fleet-agent. Split them so the
    # installer can leave the cluster-admin grant out, which is the default.
    cd /manifests/mcp/ServiceAccounts; \
    awk '/^---$/ { n++; next } { print > ("part" n ".yaml") }' mcp-spoke.yaml; \
    mkdir -p /optional; \
    mv part.yaml  mcp-spoke-sa.yaml; \
    mv part1.yaml /optional/mcp-spoke-cluster-admin.yaml; \
    rm mcp-spoke.yaml; \
    grep -q 'kind: ServiceAccount' mcp-spoke-sa.yaml; \
    grep -q 'kind: ClusterRoleBinding' /optional/mcp-spoke-cluster-admin.yaml; \
    grep -q 'name: cluster-admin' /optional/mcp-spoke-cluster-admin.yaml; \
    test "$(grep -c 'cluster-admin' mcp-spoke-sa.yaml || true)" = "0"

ENTRYPOINT ["/usr/local/bin/install.sh"]
