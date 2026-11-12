#!/usr/bin/env bash
# Task-clone spike, Linux side. Runs inside a throwaway privileged container:
#   docker run --rm --privileged --name fusor-spike17-FS \
#     -v USERDIR:/user:ro -v ASSETS:/assets:ro -v OUT:/out IMAGE /assets/linux-run.sh FS
# FS is ext4, btrfs or xfs. It loop-mounts a fresh sparse image of that filesystem,
# copies the stand-in user repos onto it (untimed), and runs the clone and snapshot
# measurements there. On ext4 it also re-runs the attack script.
set -euo pipefail
FS=${1:?ext4|btrfs|xfs}

apt-get update -qq > /dev/null
DEBIAN_FRONTEND=noninteractive apt-get install -y -qq git python3 btrfs-progs xfsprogs \
    e2fsprogs > /dev/null

truncate -s 48G /fs.img
case $FS in
    ext4) mkfs.ext4 -q /fs.img ;;
    btrfs) mkfs.btrfs -q /fs.img ;;
    xfs) mkfs.xfs -q -m reflink=1 /fs.img ;;
esac
mkdir -p /mnt/fs && mount -o loop /fs.img /mnt/fs

{
    echo "fs=$FS kernel=$(uname -r) git=$(git --version | cut -d' ' -f3) cpus=$(nproc)"
    echo "coreutils=$(cp --version | head -1)"
} > "/out/linux-$FS-env.txt"

cp -a /user /mnt/fs/user
chown -R root:root /mnt/fs/user   # the harness owns its copies; git refuses other owners
sync

P="python3 -I /assets/measure.py"
# Clone behaviour does not depend on reflinks, so clones are measured on ext4 only.
if [ "$FS" = ext4 ]; then
    $P clones --work /mnt/fs/work --user /mnt/fs/user --repos cargo,axios,fusor,linux --reps 3 \
        --bare-mode copy > "/out/linux-$FS-clones.jsonl"
fi
case $FS in
    ext4) M=cp-plain,cp-hardlink ;;
    btrfs) M=cp-reflink,btrfs-snapshot,cp-plain ;;
    xfs) M=cp-reflink,cp-plain ;;
esac
$P snapshots --work /mnt/fs/work --user /mnt/fs/user \
    --repos linux,axios:node_modules,fusor:target --methods "$M" --reps 3 --minimal-stat --bare-mode copy \
    > "/out/linux-$FS-snapshots.jsonl"
if [ "$FS" = ext4 ]; then
    bash /assets/attacks.sh /mnt/fs/attacks > /out/linux-attacks.txt 2>&1 || true
fi
umount /mnt/fs
rm -f /fs.img
echo done
