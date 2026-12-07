#!/bin/bash
#
# OpenSpoke spoke installer.
#
# Runs inside the target cluster and applies the spoke manifests baked into
# this image. Everything it needs is in the image; it fetches nothing at run
# time.
#
# The thing this script is most careful about is not the install. It is being
# able to say afterwards, with evidence, that nothing else on the cluster was
# disturbed, and that the spoke it just installed actually works. An earlier
# version printed pod states two seconds after applying and called that done;
# on one cluster it said done while opensearch was about to crash-loop
# five times. So: it validates against the apiserver before touching
# anything, waits for readiness, looks a second time after things settle, and
# ends with one line that says plainly whether it worked.
#
# Environment:
#   SPOKE_ID             required, e.g. spoke-0005. Recorded as a label on
#                        every object this installer owns.
#   STORAGE_CLASS        StorageClass for the four PVCs. Default local-path.
#                        Prefer a network-backed class: local-path consumes
#                        node disk without declaring it to the scheduler, so
#                        it can push a node into DiskPressure and get the
#                        pods already on that node evicted.
#   GRANT_CLUSTER_ADMIN  true also binds the spoke MCP ServiceAccount to
#                        cluster-admin. Needed only where fleet_agent_install
#                        will be used. Default false; the MCP gets read-only
#                        access either way, from mcp-spoke-observer.
#   ALLOW_ADOPT          true proceeds when an object this installer would
#                        create already exists without this installer's
#                        label, and forces field conflicts. Default false,
#                        i.e. stop rather than take over someone else's work.
#   ALLOW_TIGHT_DISK     true proceeds when the volumes would claim more than
#                        HALF of the chosen node's ephemeral storage and the
#                        StorageClass is node-local. Default false.
#   DRY_RUN              true runs every check, offers every manifest to the
#                        apiserver for validation, and leaves nothing behind.
#                        Default false.
#   TUNNEL_TOKEN         this spoke's tunnel token. When set, the installer
#                        creates tunnel-client-secret itself instead of
#                        leaving it to be done by hand afterwards. Never
#                        printed. Optional.
#   UNINSTALL            true removes the spoke instead of installing it, and
#                        only objects carrying this installer's label.
#                        Default false.
#   READY_TIMEOUT        seconds to wait for the spoke to become ready.
#                        Default 900. The kernel installs torch on a cold
#                        cache, which is the slow part.
#   SETTLE_SECONDS       seconds to wait before looking at the rest of the
#                        cluster a second time. Default 120. Eviction under
#                        disk or memory pressure does not happen in the first
#                        two seconds, which is why one look is not enough.
#
# Exit codes:
#   0  installed, every workload ready, nothing else on the cluster changed
#   1  something failed, timed out, or changed that should not have
#   2  installed and healthy except for the per-spoke tunnel secret, which
#      this image cannot carry. Create it and the spoke is complete.
#
set -euo pipefail

SPOKE_ID="${SPOKE_ID:-}"
STORAGE_CLASS="${STORAGE_CLASS:-local-path}"
GRANT_CLUSTER_ADMIN="${GRANT_CLUSTER_ADMIN:-false}"
ALLOW_ADOPT="${ALLOW_ADOPT:-false}"
ALLOW_TIGHT_DISK="${ALLOW_TIGHT_DISK:-false}"
DRY_RUN="${DRY_RUN:-false}"
UNINSTALL="${UNINSTALL:-false}"
READY_TIMEOUT="${READY_TIMEOUT:-900}"
SETTLE_SECONDS="${SETTLE_SECONDS:-120}"
# Where the tunnel-client dials, when it is not the value baked into the
# tunnel-client-config ConfigMap. A spoke installed into the hub's own cluster
# dials the hub's tunnel-server Service directly, in plain text, without
# leaving the cluster: TUNNEL_HUB_URL=tunnel-server.mcp.svc.cluster.local:8080
# and TUNNEL_INSECURE=true. Optional.
TUNNEL_HUB_URL="${TUNNEL_HUB_URL:-}"
TUNNEL_INSECURE="${TUNNEL_INSECURE:-}"

NS=rag-spoke
OWNER_LABEL=openspoke.jp/installed-by
OWNER_VALUE=spoke-installer
SPOKE_LABEL=openspoke.jp/spoke-id

BEFORE=/tmp/snapshot-before.txt
AFTER=/tmp/snapshot-after.txt
AFTER2=/tmp/snapshot-settled.txt

say()  { printf '%s\n' "$*"; }
step() { printf '\n=== %s\n' "$*"; }
die()  { printf '\nSTOP: %s\n' "$*" >&2; exit 1; }

# The directories, in the order they are applied. Order matters in one place:
# the spoke MCP reads NODE_SHELL_API_KEY from the node-shell-auth Secret, and
# mcp-spoke-observer binds a ClusterRole that ships with the kernel, so
# node-shell and the kernel both go in before the MCP.
DIRS="rag-spoke node-shell kernel mcp tunnel-client"

# ---------------------------------------------------------------- snapshots
#
# The only way to say "nothing else here was affected" and mean it is to
# write down what everything looked like first, and then to look more than
# once.
#
# Pods alone are not enough. A node going NotReady, or a claim losing its
# volume, is exactly the kind of damage worth catching, and neither shows up
# as a pod change. Every line is three fields so one comparison handles all
# three kinds.

snapshot() {
  # Pods: key, node, restart counts joined so a multi-container pod still
  # occupies exactly three fields. custom-columns cannot build the key -
  # "namespace/name" is not a JSONPath and kubectl prints <none> for it,
  # which once made every key identical and the comparison meaningless.
  #
  # A pod owned by a Job is keyed jobpod: instead of pod:. Those finish and
  # are collected on their own schedule, so one disappearing during an
  # install means nothing - and these clusters run them every few minutes.
  # Reported as a change, it turned a clean install into "NOT complete" and
  # made the verdict worthless, which is worse than not checking: a report
  # that cries wolf gets ignored, and then a real finding gets ignored too.
  kubectl get pods --all-namespaces \
    -o 'jsonpath={range .items[*]}{.metadata.ownerReferences[0].kind}{"|"}{.metadata.namespace}{"/"}{.metadata.name}{" "}{.spec.nodeName}{" "}{range .status.containerStatuses[*]}{.restartCount}{","}{end}{"\n"}{end}' \
    2>/dev/null \
    | awk -F'|' 'NF > 1 { printf "%s%s\n", ($1 == "Job" ? "jobpod:" : "pod:"), $2 }' \
    | grep -vE "^(job)?pod:${NS}/" || true

  # Nodes: Ready, then the two pressure conditions concatenated. If the
  # install pushes a node into DiskPressure, this is where it shows.
  kubectl get nodes \
    -o 'jsonpath={range .items[*]}node:{.metadata.name}{" "}{range .status.conditions[?(@.type=="Ready")]}{.status}{end}{" "}{range .status.conditions[?(@.type=="DiskPressure")]}{.status}{end}/{range .status.conditions[?(@.type=="MemoryPressure")]}{.status}{end}{"\n"}{end}' \
    2>/dev/null || true

  # Claims outside the spoke: phase and bound volume.
  kubectl get persistentvolumeclaims --all-namespaces \
    -o 'jsonpath={range .items[*]}pvc:{.metadata.namespace}{"/"}{.metadata.name}{" "}{.status.phase}{" "}{.spec.volumeName}{"\n"}{end}' \
    2>/dev/null | grep -v "^pvc:${NS}/" || true
}

take_snapshot() {
  snapshot | sed '/^[[:space:]]*$/d' | sort > "$1"
  say "$(wc -l < "$1" | tr -d ' ') objects recorded outside ${NS}"
}

# Prints nothing when nothing changed. Objects appearing are normal - these
# clusters run CronJobs every few minutes - so only changes and
# disappearances are reported.
compare() {
  awk '
    NR == FNR { f2[$1] = $2; f3[$1] = $3; next }
    {
      key = $1
      if (!(key in f2)) next
      if (f2[key] != $2 || f3[key] != $3)
        printf "  changed  %s   %s %s -> %s %s\n", key, f2[key], f3[key], $2, $3
      seen[key] = 1
    }
    END {
      for (key in f2)
        if (!(key in seen) && key !~ /^jobpod:/)
          printf "  gone     %s   (was %s %s)\n", key, f2[key], f3[key]
    }
  ' "$1" "$2"
}

report_comparison() {
  findings="$(compare "$1" "$2")"
  if [ -z "${findings}" ]; then
    say "nothing outside ${NS} changed, moved, restarted or disappeared."
    return 0
  fi
  say "things outside ${NS} changed:"
  say "${findings}"
  say ""
  say "A pod can restart or move for reasons of its own, and a CronJob's pod"
  say "finishing looks like a change, so read each line before concluding."
  return 1
}

# ---------------------------------------------------------------- settings

step "settings"
say "spoke id            : ${SPOKE_ID:-(unset)}"
say "mode                : $([ "${UNINSTALL}" = "true" ] && echo uninstall || echo install)"
say "storage class       : ${STORAGE_CLASS}"
say "grant cluster-admin : ${GRANT_CLUSTER_ADMIN}"
say "allow adopt         : ${ALLOW_ADOPT}"
say "allow tight disk    : ${ALLOW_TIGHT_DISK}"
say "dry run             : ${DRY_RUN}"
say "ready timeout       : ${READY_TIMEOUT}s"
say "settle              : ${SETTLE_SECONDS}s"

[ -n "${SPOKE_ID}" ] || die "SPOKE_ID is not set."
case "${SPOKE_ID}" in
  spoke-[0-9][0-9][0-9][0-9]) ;;
  *) die "SPOKE_ID must look like spoke-0005, got '${SPOKE_ID}'." ;;
esac

step "cluster reachable"
kubectl version --output=yaml >/dev/null \
  || die "cannot reach the kube-apiserver."
say "ok"

# Server-side apply, and it has to be.
#
# Client-side apply stores a copy of the whole object in a
# last-applied-configuration annotation so the next apply can diff against
# it. Annotations cap at 262144 bytes. The kernel carries its code in a
# ConfigMap of roughly 990 KB, so client-side apply does not warn, it
# refuses the object: "metadata.annotations: Too long". Server-side apply
# keeps field ownership in managedFields and has no such limit.
#
# Conflicts are left to fail rather than forced. A conflict is the apiserver
# saying another manager owns this field, which is the same thing the
# ownership checks below are looking for, so it should stop the install.
APPLY_ARGS="--server-side --field-manager=spoke-installer"
if [ "${ALLOW_ADOPT}" = "true" ]; then
  APPLY_ARGS="${APPLY_ARGS} --force-conflicts"
fi

apply_file() {
  # shellcheck disable=SC2086
  kubectl apply ${APPLY_ARGS} "$@"
}

owner_of() {
  kubectl get "$1" "$2" \
    -o "jsonpath={.metadata.labels['openspoke\\.jp/installed-by']}" 2>/dev/null || true
}

# --------------------------------------------------------------- uninstall
#
# Deletes only what carries this installer's label. An object without the
# label was put there by someone else and is left alone, which is the same
# rule the install side uses in the other direction.
#
# This exists because the first time an install failed half way through, the
# cleanup was done by hand from the shell. Doing that by hand is how the
# wrong namespace gets deleted.

if [ "${UNINSTALL}" = "true" ]; then
  step "what would be removed"
  to_delete=""
  if kubectl get namespace "${NS}" >/dev/null 2>&1; then
    o="$(owner_of namespace "${NS}")"
    if [ "${o}" = "${OWNER_VALUE}" ]; then
      say "namespace/${NS}: ours. Will be deleted with everything in it."
      to_delete="${to_delete} namespace/${NS}"
    else
      die "namespace ${NS} exists but is not ours (installed-by='${o}').
This installer will not delete a namespace it did not create."
    fi
  else
    say "namespace/${NS}: absent"
  fi

  for pair in \
    "clusterrole/rag-backend-kernel-observer-spoke" \
    "clusterrolebinding/rag-backend-kernel-observer-spoke" \
    "clusterrolebinding/mcp-spoke-observer" \
    "clusterrolebinding/mcp-spoke" \
  ; do
    kind="${pair%%/*}"; name="${pair##*/}"
    if ! kubectl get "${kind}" "${name}" >/dev/null 2>&1; then
      say "${pair}: absent"
      continue
    fi
    o="$(owner_of "${kind}" "${name}")"
    if [ "${o}" = "${OWNER_VALUE}" ]; then
      say "${pair}: ours. Will be deleted."
      to_delete="${to_delete} ${pair}"
    else
      say "${pair}: NOT ours (installed-by='${o}'). Left alone."
    fi
  done

  if [ -z "${to_delete}" ]; then
    step "nothing to remove"
    exit 0
  fi

  if [ "${DRY_RUN}" = "true" ]; then
    step "DRY_RUN=true, nothing was deleted"
    exit 0
  fi

  step "baseline before removing"
  take_snapshot "${BEFORE}"

  step "removing"
  for pair in ${to_delete}; do
    kubectl delete "${pair}" --wait=true
  done

  step "waiting ${SETTLE_SECONDS}s before looking at the rest of the cluster"
  sleep "${SETTLE_SECONDS}"

  step "comparing against the baseline"
  rc=0
  take_snapshot "${AFTER}"
  report_comparison "${BEFORE}" "${AFTER}" || rc=1

  step "result"
  if [ "${rc}" = "0" ]; then
    say "RESULT: removed. Nothing else on the cluster changed."
    exit 0
  fi
  say "RESULT: removed, but something else changed. Read the comparison above."
  exit 1
fi

# ---------------------------------------------------------------- pre-flight
#
# Every check here used to be done by hand, once per cluster, and the one
# time it was skipped is the one time something was missed. A failed check
# stops the install; it does not warn and carry on.

step "storage class ${STORAGE_CLASS} exists"
kubectl get storageclass "${STORAGE_CLASS}" >/dev/null 2>&1 \
  || die "StorageClass '${STORAGE_CLASS}' not found. Available:
$(kubectl get storageclass -o name 2>/dev/null || echo '  (none readable)')"
provisioner="$(kubectl get storageclass "${STORAGE_CLASS}" \
                 -o jsonpath='{.provisioner}' 2>/dev/null || true)"
binding="$(kubectl get storageclass "${STORAGE_CLASS}" \
             -o jsonpath='{.volumeBindingMode}' 2>/dev/null || true)"
say "ok (provisioner ${provisioner:-unknown}, binding ${binding:-Immediate})"

NODE_LOCAL=false
case "${provisioner}" in
  rancher.io/local-path|kubernetes.io/no-provisioner)
    NODE_LOCAL=true
    say "NOTE: this class is node-local. Its volumes consume node disk"
    say "      without declaring it to the scheduler, so a full node evicts"
    say "      whatever else is on it. On a node that also runs workloads"
    say "      you care about, prefer a network-backed class."
    ;;
esac

step "exactly one node carries spoke-node=enable"
# opensearch, memgraph and qdrant have a required nodeAffinity on this label.
# Zero nodes and they never schedule; several and their volumes land on
# different disks, which is how one cluster broke.
labelled="$(kubectl get nodes -l spoke-node=enable -o name 2>/dev/null | wc -l | tr -d ' ')"
case "${labelled}" in
  1) SPOKE_NODE="$(kubectl get nodes -l spoke-node=enable \
                     -o jsonpath='{.items[0].metadata.name}')"
     say "ok (${SPOKE_NODE})" ;;
  0) die "no node carries spoke-node=enable. Label exactly one:
  kubectl label node <node> spoke-node=enable
Pick one with room for the four volumes and with memory to spare." ;;
  *) die "${labelled} nodes carry spoke-node=enable. Exactly one is required,
otherwise the volumes land on different disks." ;;
esac

# ------------------------------------------------------- the chosen node
#
# Which node carries the label is the single most consequential decision in
# this whole procedure, and until now this script only counted them. It
# cannot choose for you - it cannot see actual free disk, only what the
# scheduler was told - but it can refuse the obviously bad case and show you
# who would be hurt if the disk filled up.

to_bytes() {
  # Accepts a plain number of bytes or a Ki/Mi/Gi/Ti suffix.
  case "$1" in
    *Ki) echo $(( ${1%Ki} * 1024 )) ;;
    *Mi) echo $(( ${1%Mi} * 1024 * 1024 )) ;;
    *Gi) echo $(( ${1%Gi} * 1024 * 1024 * 1024 )) ;;
    *Ti) echo $(( ${1%Ti} * 1024 * 1024 * 1024 * 1024 )) ;;
    ''|*[!0-9]*) echo 0 ;;
    *) echo "$1" ;;
  esac
}

step "what the volumes will claim on ${SPOKE_NODE}"
pvc_total=0
for f in /manifests/rag-spoke/PVC/*.yaml; do
  size="$(awk '/^ *storage: /{print $2; exit}' "${f}")"
  b="$(to_bytes "${size}")"
  [ "${b}" -gt 0 ] || die "cannot read a storage size from ${f} (got '${size}')."
  say "  $(basename "${f}" .yaml): ${size}"
  pvc_total=$(( pvc_total + b ))
done
say "  total: $(( pvc_total / 1024 / 1024 / 1024 ))Gi"

if [ "${NODE_LOCAL}" = "true" ]; then
  alloc_raw="$(kubectl get node "${SPOKE_NODE}" \
                 -o jsonpath='{.status.allocatable.ephemeral-storage}' 2>/dev/null || true)"
  alloc="$(to_bytes "${alloc_raw}")"
  if [ "${alloc}" -le 0 ]; then
    die "cannot read allocatable ephemeral-storage from ${SPOKE_NODE}
(got '${alloc_raw}'). With a node-local StorageClass there is then no way to
tell whether the volumes fit, so this stops here. Use a network-backed class,
or set ALLOW_TIGHT_DISK=true to proceed without the check."
  fi
  say "  node allocatable ephemeral-storage: $(( alloc / 1024 / 1024 / 1024 ))Gi"
  pct=$(( pvc_total * 100 / alloc ))
  say "  the volumes are ${pct}% of it"
  if [ "${pct}" -ge 50 ]; then
    if [ "${ALLOW_TIGHT_DISK}" = "true" ]; then
      say "  ALLOW_TIGHT_DISK=true, proceeding anyway."
    else
      die "the volumes would claim ${pct}% of ${SPOKE_NODE}'s ephemeral storage,
and ${STORAGE_CLASS} is node-local, so none of it is declared to the
scheduler. If they fill, the kubelet evicts pods on this node. Use a
network-backed StorageClass, pick a bigger node, or set
ALLOW_TIGHT_DISK=true if you have measured the real free space yourself."
    fi
  fi

  # Under disk pressure the kubelet sorts by (1) usage over requests,
  # (2) priority, (3) usage/requests ratio. A pod that declares no requests
  # at all is over its requests the moment it uses anything, so it goes
  # first - whatever its priority. These are the pods that would pay.
  step "pods on ${SPOKE_NODE} that would be evicted first"
  besteffort="$(kubectl get pods --all-namespaces \
    --field-selector "spec.nodeName=${SPOKE_NODE}" \
    -o 'jsonpath={range .items[*]}{.status.qosClass}{" "}{.metadata.namespace}{"/"}{.metadata.name}{"\n"}{end}' \
    2>/dev/null | awk '$1 == "BestEffort" {print "  " $2}' | sort || true)"
  if [ -z "${besteffort}" ]; then
    say "  none: every pod on this node declares resource requests."
  else
    say "${besteffort}"
    say ""
    say "  These declare no requests, so the kubelet evicts them before"
    say "  anything else on this node, regardless of priority."
  fi
fi

step "namespace ${NS}"
if kubectl get namespace "${NS}" >/dev/null 2>&1; then
  owner="$(owner_of namespace "${NS}")"
  if [ "${owner}" = "${OWNER_VALUE}" ]; then
    say "exists and is ours. Re-running as an update."
  elif [ "${ALLOW_ADOPT}" = "true" ]; then
    say "exists and is NOT ours, but ALLOW_ADOPT=true. Taking it over."
  else
    die "namespace ${NS} already exists and was not created by this installer.
Inspect it first. Set ALLOW_ADOPT=true only if taking it over is intended."
  fi
else
  say "does not exist. Will be created."
fi

step "cluster-scoped objects this installer creates"
check_cluster_scoped() {
  kind="$1"; name="$2"
  if ! kubectl get "${kind}" "${name}" >/dev/null 2>&1; then
    say "${kind}/${name}: free"
    return
  fi
  owner="$(owner_of "${kind}" "${name}")"
  created="$(kubectl get "${kind}" "${name}" \
               -o jsonpath='{.metadata.creationTimestamp}' 2>/dev/null || true)"
  if [ "${owner}" = "${OWNER_VALUE}" ]; then
    say "${kind}/${name}: exists, ours (created ${created})"
  elif [ "${ALLOW_ADOPT}" = "true" ]; then
    say "${kind}/${name}: exists, NOT ours (created ${created}) - adopting"
  else
    die "${kind}/${name} already exists and was not created by this installer
(created ${created}). Applying over it would take over an object someone
else owns. Set ALLOW_ADOPT=true only if that is intended."
  fi
}
check_cluster_scoped clusterrole        rag-backend-kernel-observer-spoke
check_cluster_scoped clusterrolebinding rag-backend-kernel-observer-spoke
check_cluster_scoped clusterrolebinding mcp-spoke-observer
if [ "${GRANT_CLUSTER_ADMIN}" = "true" ]; then
  check_cluster_scoped clusterrolebinding mcp-spoke
fi

# ------------------------------------------------------------ storage class

if [ "${STORAGE_CLASS}" != "local-path" ]; then
  step "rewriting the four PVCs to ${STORAGE_CLASS}"
  sed -i "s|^\( *storageClassName: *\)local-path *$|\1${STORAGE_CLASS}|" \
    /manifests/rag-spoke/PVC/*.yaml
  left="$(grep -l 'local-path' /manifests/rag-spoke/PVC/*.yaml || true)"
  [ -z "${left}" ] || die "local-path still present after the rewrite in:
${left}"
  grep -H 'storageClassName' /manifests/rag-spoke/PVC/*.yaml
fi

# ----------------------------------------------------- the transformers pin
#
# The kernel's init container pins torch to 2.5.1 but installs transformers
# unpinned, so a fresh install takes whatever is newest. 5.19.0 put
# get_device_type on the import path and 5.20 raised the torch floor to 2.6;
# either one leaves a CPU-only spoke with a kernel that will not start.
# 5.18 is the last release that works with torch 2.5.1, and
# sentence-transformers 6.2.0 accepts it (transformers>=5.0,<6.0).
#
# Applied here rather than in the manifest because that same manifest is
# delivered to the spokes that already exist, and editing it would replace
# the kernel pod on every one of them over a bug none of them can hit: their
# package cache is warm, so the init container exits at its cache check and
# never re-runs this step.
#
# This is a stopgap, and it has a cost worth stating: the repository reads as
# unpinned while the cluster has a pin, which will confuse whoever looks next.
# When a kernel restart across the existing spokes is acceptable, pin it in
# the manifest and delete this block.
KERNEL_DEPLOY=/manifests/kernel/Deployments/rag-backend-kernel.yaml

step "transformers pin"
if grep -q "transformers<5.19" "${KERNEL_DEPLOY}"; then
  say "already pinned in the manifest. Nothing to do, and this block can go."
elif grep -qE "[\"']transformers *[<>=]" "${KERNEL_DEPLOY}"; then
  # The manifest now carries its own version range (since 2026-11-25:
  # "transformers>=4.44,<5.0", which goes with torch 2.5.1). Leave it be.
  say "the manifest already gives transformers a version range:"
  grep -nE "[\"']transformers *[<>=]" "${KERNEL_DEPLOY}"
elif grep -qE "^ *transformers tqdm huggingface-hub" "${KERNEL_DEPLOY}"; then
  sed -i "s|^\( *\)transformers tqdm huggingface-hub|\1'transformers<5.19' tqdm huggingface-hub|" \
    "${KERNEL_DEPLOY}"
  grep -q "transformers<5.19" "${KERNEL_DEPLOY}" \
    || die "the pin did not apply to ${KERNEL_DEPLOY}."
  if grep -qE "^ *transformers tqdm huggingface-hub" "${KERNEL_DEPLOY}"; then
    die "the unpinned transformers line is still present after the rewrite."
  fi
  say "pinned to transformers<5.19"
  grep -n "transformers<5.19" "${KERNEL_DEPLOY}"
else
  die "found neither a pinned nor an unpinned transformers line in
${KERNEL_DEPLOY}. The manifest has changed shape; read it before installing,
because a kernel that cannot start is the failure this check exists to stop."
fi

# ---------------------------------------------------------------- the plan

# ------------------------------------------------- where the tunnel dials

TUNNEL_CM=/manifests/tunnel-client/ConfigMaps/tunnel-client-config.yaml
if [ -n "${TUNNEL_HUB_URL}" ] || [ -n "${TUNNEL_INSECURE}" ]; then
  step "tunnel-client-config"
  if [ -n "${TUNNEL_HUB_URL}" ]; then
    sed -i "s|^\( *hub_url: *\).*$|\1\"${TUNNEL_HUB_URL}\"|" "${TUNNEL_CM}"
  fi
  if [ -n "${TUNNEL_INSECURE}" ]; then
    sed -i "s|^\( *insecure: *\).*$|\1\"${TUNNEL_INSECURE}\"|" "${TUNNEL_CM}"
  fi
  grep -E '^ *(hub_url|insecure):' "${TUNNEL_CM}"
fi

step "what will be applied"
find /manifests -name '*.yaml' | sort
if [ "${GRANT_CLUSTER_ADMIN}" = "true" ]; then
  say "/optional/mcp-spoke-cluster-admin.yaml   (GRANT_CLUSTER_ADMIN=true)"
else
  say "(cluster-admin grant left out)"
fi

# -------------------------------------------------------------- validation
#
# This is the step the earlier version did not have, and its absence cost a
# half-installed cluster: the dry run printed a file list, said every check
# passed, and the real run then died on the kernel ConfigMap after creating
# three directories' worth of objects.
#
# Everything below the namespace is namespaced, so the apiserver cannot be
# asked about any of it until the namespace exists. So create the namespace
# first - it is cheap, it is labelled as ours, and on a dry run it is removed
# again - and then offer every manifest for a server-side dry run. That
# catches what a file list cannot: size limits, admission webhooks, fields
# the apiserver rejects.

step "namespace"
NS_CREATED_HERE=false
if ! kubectl get namespace "${NS}" >/dev/null 2>&1; then
  NS_CREATED_HERE=true
fi
apply_file -f /manifests/rag-spoke/Namespace/rag-spoke.yaml
kubectl label namespace "${NS}" \
  "${OWNER_LABEL}=${OWNER_VALUE}" "${SPOKE_LABEL}=${SPOKE_ID}" --overwrite

step "offering every manifest to the apiserver"
for d in ${DIRS}; do
  say "--- /manifests/${d}"
  # shellcheck disable=SC2086
  kubectl apply ${APPLY_ARGS} --dry-run=server -R -f "/manifests/${d}" >/dev/null \
    || die "the apiserver rejected something in /manifests/${d}. Nothing has
been applied beyond the namespace. Run again with the error above fixed."
done
if [ "${GRANT_CLUSTER_ADMIN}" = "true" ]; then
  # shellcheck disable=SC2086
  kubectl apply ${APPLY_ARGS} --dry-run=server -f /optional/mcp-spoke-cluster-admin.yaml >/dev/null \
    || die "the apiserver rejected /optional/mcp-spoke-cluster-admin.yaml."
fi
say "the apiserver accepts every manifest."

if [ "${DRY_RUN}" = "true" ]; then
  if [ "${NS_CREATED_HERE}" = "true" ]; then
    step "removing the namespace this dry run created"
    kubectl delete namespace "${NS}" --wait=true
    say "removed. The cluster is as it was."
  else
    say ""
    say "Namespace ${NS} already existed and was left in place."
  fi
  step "DRY_RUN=true: every check passed and the apiserver accepts everything"
  say "What this did NOT do: apply anything, start any pod, or prove that the"
  say "workloads become healthy. Run with DRY_RUN=false for that."
  exit 0
fi

# ------------------------------------------------- the tunnel secret, if given
#
# tunnel-client-secret holds this spoke's own identity and token, so it
# cannot be baked into an image every spoke shares. Until now that meant a
# person read the token out of the hub and typed it into the target cluster,
# which puts the value through a command line and a transcript on the way.
#
# TUNNEL_TOKEN lets whatever already holds the token create the Secret
# instead. It is created here - after the namespace exists, before the check
# further down - so a first install finishes in one run rather than ending
# "healthy except the tunnel secret".
#
# What this costs, stated plainly: the token arrives in this pod's
# environment and is readable by anyone who can read pods in this namespace
# until the pod is deleted. The right answer is for the spoke to obtain its
# own token from the hub on first contact, which it cannot do before the
# tunnel it is being given exists. This is better than a person relaying the
# value and worse than that.
if [ -n "${TUNNEL_TOKEN:-}" ]; then
  step "tunnel-client-secret from TUNNEL_TOKEN"
  if kubectl get secret tunnel-client-secret -n "${NS}" >/dev/null 2>&1; then
    say "already exists. Left alone."
  else
    kubectl create secret generic tunnel-client-secret -n "${NS}" \
      --from-literal=spoke_id="${SPOKE_ID}" \
      --from-literal=token="${TUNNEL_TOKEN}" >/dev/null \
      || die "could not create tunnel-client-secret in ${NS}."
    say "created."
  fi
fi

# ------------------------------------------- credentials handed over by a hub
#
# A hub that is not the original development one cannot use the Secrets that
# were once kept beside these manifests, so it hands its own values over here
# and they are not baked into the image. Each one becomes a Secret in ${NS}
# when given and not already there; an existing Secret is left alone.
#
#   MCP_API_KEY               mcp-api-key: the key the hub sends to this
#                             spoke's MCP (X-API-Key)
#   KEYCLOAK_CLIENT_SECRET    keycloak-client-secret: the hub's mcp-server client
#   NODE_SHELL_API_KEY        node-shell-auth: between the spoke MCP and node-shell
#   PULL_SECRET_DOCKERCONFIG  openspoke-registry: .dockerconfigjson for the
#                             registry the spoke's images come from

make_secret() {
  # make_secret NAME then kubectl create secret arguments
  local name="$1"
  shift
  if kubectl get secret "${name}" -n "${NS}" >/dev/null 2>&1; then
    say "${name}: already exists. Left alone."
    return 0
  fi
  kubectl create secret "$@" -n "${NS}" >/dev/null \
    || die "could not create ${name} in ${NS}."
  say "${name}: created."
}

if [ -n "${MCP_API_KEY:-}${KEYCLOAK_CLIENT_SECRET:-}${NODE_SHELL_API_KEY:-}${PULL_SECRET_DOCKERCONFIG:-}" ]; then
  step "secrets handed over by the hub"
  if [ -n "${MCP_API_KEY:-}" ]; then
    make_secret mcp-api-key generic mcp-api-key --from-literal=api-key="${MCP_API_KEY}"
  fi
  if [ -n "${KEYCLOAK_CLIENT_SECRET:-}" ]; then
    make_secret keycloak-client-secret generic keycloak-client-secret \
      --from-literal=client-secret="${KEYCLOAK_CLIENT_SECRET}"
  fi
  if [ -n "${NODE_SHELL_API_KEY:-}" ]; then
    make_secret node-shell-auth generic node-shell-auth --from-literal=api_key="${NODE_SHELL_API_KEY}"
  fi
  if [ -n "${PULL_SECRET_DOCKERCONFIG:-}" ]; then
    printf '%s' "${PULL_SECRET_DOCKERCONFIG}" > /tmp/dockerconfig.json
    make_secret openspoke-registry generic openspoke-registry \
      --type=kubernetes.io/dockerconfigjson --from-file=.dockerconfigjson=/tmp/dockerconfig.json
    rm -f /tmp/dockerconfig.json
  fi
fi

# -------------------------------------------------------------- baseline

step "baseline of everything outside ${NS}"
take_snapshot "${BEFORE}"

# ----------------------------------------------------------------- apply

apply_dir() {
  say "--- ${1}"
  apply_file -R -f "${1}"
}

step "applying"
for d in ${DIRS}; do
  apply_dir "/manifests/${d}"
done

if [ "${GRANT_CLUSTER_ADMIN}" = "true" ]; then
  step "cluster-admin grant for the spoke MCP (GRANT_CLUSTER_ADMIN=true)"
  apply_file -f /optional/mcp-spoke-cluster-admin.yaml
fi

step "labelling the cluster-scoped objects as ours"
for pair in \
  "clusterrole/rag-backend-kernel-observer-spoke" \
  "clusterrolebinding/rag-backend-kernel-observer-spoke" \
  "clusterrolebinding/mcp-spoke-observer" \
; do
  kubectl label "${pair}" \
    "${OWNER_LABEL}=${OWNER_VALUE}" "${SPOKE_LABEL}=${SPOKE_ID}" --overwrite
done
if [ "${GRANT_CLUSTER_ADMIN}" = "true" ]; then
  kubectl label clusterrolebinding/mcp-spoke \
    "${OWNER_LABEL}=${OWNER_VALUE}" "${SPOKE_LABEL}=${SPOKE_ID}" --overwrite
fi

# --------------------------------------------------------- the tunnel secret
#
# tunnel-client-secret holds this spoke's own identity and token, so it
# cannot be baked into an image shared by every spoke. Without it the
# tunnel-client pod never becomes ready, which would otherwise look like a
# failed install, so check for it and take it into account below rather than
# waiting out the clock on a pod that cannot start.

step "tunnel-client-secret"
TUNNEL_SECRET=absent
if kubectl get secret tunnel-client-secret -n "${NS}" >/dev/null 2>&1; then
  if kubectl get secret tunnel-client-secret -n "${NS}" \
       -o jsonpath='{.data.token}' 2>/dev/null | grep -q .; then
    TUNNEL_SECRET=present
    say "present, with a token."
  else
    TUNNEL_SECRET=broken
    say "present but has no 'token' key. The tunnel-client cannot use it."
  fi
else
  say "absent. The tunnel-client will stay unready until it exists:"
  say "  kubectl create secret generic tunnel-client-secret -n ${NS} \\"
  say "    --from-literal=spoke_id=${SPOKE_ID} --from-literal=token=<token>"
  say "Everything else is expected to come up without it."
fi

# ------------------------------------------------------------- readiness
#
# An install that applied cleanly and left a crash-looping pod is a failed
# install. This waits for the real thing and says which workload is holding
# it up, rather than printing a two-second-old snapshot and calling it done.

workload_status() {
  kubectl get deployments -n "${NS}" \
    -o 'jsonpath={range .items[*]}deploy:{.metadata.name}{" "}{.status.readyReplicas}{"/"}{.spec.replicas}{"\n"}{end}' \
    2>/dev/null || true
  kubectl get daemonsets -n "${NS}" \
    -o 'jsonpath={range .items[*]}ds:{.metadata.name}{" "}{.status.numberReady}{"/"}{.status.desiredNumberScheduled}{"\n"}{end}' \
    2>/dev/null || true
}

# A workload whose ready count differs from its desired count, with the
# tunnel-client excused when its secret is missing. An absent readyReplicas
# field prints as empty, which awk reads as zero.
not_ready() {
  workload_status | awk -v skip="${1:-}" -F'[ /]' '
    {
      name = $1
      r = ($2 == "" ? 0 : $2) + 0
      d = ($3 == "" ? 0 : $3) + 0
      if (skip != "" && name == skip) next
      if (d == 0 || r != d) printf "  %s %d/%d\n", name, r, d
    }'
}

# Pods that are failing rather than starting. Two restarts is the line: the
# kernel legitimately takes minutes on a cold cache but does not restart,
# while opensearch on a volume it cannot write to restarts immediately.
problems() {
  kubectl get pods -n "${NS}" \
    -o 'jsonpath={range .items[*]}{.metadata.name}{"|"}{range .status.containerStatuses[*]}{.restartCount}{","}{end}{"|"}{range .status.containerStatuses[*]}{.state.waiting.reason}{","}{end}{range .status.initContainerStatuses[*]}{.state.waiting.reason}{","}{end}{"\n"}{end}' \
    2>/dev/null | awk -v skip="${1:-}" -F'|' '
      $1 != "" {
        if (skip != "" && index($1, skip) == 1) next
        bad = 0
        n = split($2, rc, ",")
        for (i = 1; i <= n; i++) if (rc[i] + 0 >= 2) bad = 1
        if ($3 ~ /CrashLoopBackOff|ImagePullBackOff|ErrImagePull|CreateContainerConfigError|CreateContainerError|InvalidImageName/) bad = 1
        if (bad) printf "  %s  restarts=%s  waiting=%s\n", $1, $2, $3
      }' || true
}

# One decision, applied to both checks: without its own secret the
# tunnel-client cannot start, so it is neither expected to be ready nor
# counted as broken.
SKIP_WORKLOAD=""
SKIP_POD=""
if [ "${TUNNEL_SECRET}" != "present" ]; then
  SKIP_WORKLOAD="deploy:tunnel-client"
  SKIP_POD="tunnel-client-"
fi

step "waiting for the spoke to become ready (up to ${READY_TIMEOUT}s)"
READY_RESULT=unknown
waited=0
interval=10
while :; do
  bad="$(problems "${SKIP_POD}")"
  if [ -n "${bad}" ]; then
    say "a pod is failing rather than starting:"
    say "${bad}"
    READY_RESULT=failed
    break
  fi
  pending="$(not_ready "${SKIP_WORKLOAD}")"
  if [ -z "${pending}" ]; then
    say "[${waited}s] every workload is ready."
    READY_RESULT=ready
    break
  fi
  if [ "${waited}" -ge "${READY_TIMEOUT}" ]; then
    say "[${waited}s] still not ready:"
    say "${pending}"
    READY_RESULT=timeout
    break
  fi
  if [ $(( waited % 60 )) -eq 0 ]; then
    say "[${waited}s] waiting on:"
    say "${pending}"
  fi
  sleep "${interval}"
  waited=$(( waited + interval ))
done

step "spoke state"
kubectl get pods -n "${NS}" -o wide --no-headers || true
say ""
kubectl get persistentvolumeclaims -n "${NS}" --no-headers || true
say ""
workload_status

# ------------------------------------------------------------- comparisons
#
# Twice, deliberately. Eviction under disk or memory pressure does not happen
# in the first two seconds; the first look proves the apply itself was quiet,
# the second proves the spoke running is quiet too.

step "comparing against the baseline (immediately after applying)"
COMPARE1=ok
take_snapshot "${AFTER}"
report_comparison "${BEFORE}" "${AFTER}" || COMPARE1=changed

step "waiting ${SETTLE_SECONDS}s and looking again"
sleep "${SETTLE_SECONDS}"
COMPARE2=ok
take_snapshot "${AFTER2}"
report_comparison "${BEFORE}" "${AFTER2}" || COMPARE2=changed

# ----------------------------------------------------------------- verdict

step "result"
say "workloads        : ${READY_RESULT}"
say "tunnel secret    : ${TUNNEL_SECRET}"
say "cluster at apply : ${COMPARE1}"
say "cluster settled  : ${COMPARE2}"
say ""

rc=0
case "${READY_RESULT}" in
  ready) ;;
  *) rc=1 ;;
esac
[ "${COMPARE1}" = "ok" ] || rc=1
[ "${COMPARE2}" = "ok" ] || rc=1

if [ "${rc}" = "0" ] && [ "${TUNNEL_SECRET}" = "present" ]; then
  say "RESULT: installed. Every workload is ready and nothing else on this"
  say "cluster changed, checked twice ${SETTLE_SECONDS}s apart."
  exit 0
fi

if [ "${rc}" = "0" ]; then
  say "RESULT: installed and healthy, except that tunnel-client-secret is"
  say "${TUNNEL_SECRET}, so the hub cannot reach this spoke yet. Create it:"
  say "  kubectl create secret generic tunnel-client-secret -n ${NS} \\"
  say "    --from-literal=spoke_id=${SPOKE_ID} --from-literal=token=<token>"
  say "Nothing else on this cluster changed, checked twice."
  exit 2
fi

say "RESULT: NOT complete. Read the lines above before doing anything else."
say "To remove what this installer created, and only that, run it again with"
say "UNINSTALL=true."
exit 1
