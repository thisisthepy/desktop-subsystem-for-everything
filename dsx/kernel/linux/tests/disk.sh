#!/usr/bin/env bash
# Makes the disk that init.S mounts, and the first files it looks for:
#
#   disk.sh <the test program> <the disk to make> <the archive to make> [<the data's disk> <its key>]
#
# An EROFS image as a guest's system has it for the host's pages to be its files': not
# compressed, with the end of each file in a block of its own, and with equal pages kept once
# (chunks of a page). Two of its files hold an ext4 a page into them, as Android's APEXes do.
# holes.img has its pages of zeros left out, so the EROFS has holes there whatever mkfs.erofs made
# it; payload.img is the same file with them written. mkfs.erofs leaves those out as well from
# version 1.8 on, which Android 16 and 17 have (1.8.3), and keeps them before. The ext4 has a file
# whose second page is zeros in a block of its own. A third file, payload.erofs, holds an EROFS with the
# same files in the same way, a page into it as well. It needs mkfs.erofs (erofs-utils), mkfs.ext4 and debugfs
# (e2fsprogs), cpio and uv.
#
# checked.img is payload.img with the tree of hashes dm-verity checks it with behind it, and
# without its pages of zeros again. checked.table is what dm-verity is told of it on the loop
# device 6, image.table on 8. changed.img is the same but for one byte in the page 40 of its file
# again.txt, for the loop device 7, and lost.img has a hole in place of that page, for 9.
#
# The data's disk is an empty ext4 with what Android's /data has: encryption, fs-verity, names
# without large and small letters told apart, and quotas of owners and projects. Its file takes
# room only for what ext4 writes. It is encrypted with the key (32 bytes) as the kernel encrypts
# its writable disk "data" when the host gives that key, which needs uv.
#
# It is as a crash leaves it: a file of 100 bytes is on the ext4's list of what is not done, as one that
# was being cut is. <the data's disk without its ending>.cut has the path of its host file, and
# <the data's disk without its ending>.longer that of a file that was not being cut, and .broken that
# of one whose place of fs-verity's tree is no such place.
# The ext4 was also growing, from one group to two: what grew is in its journal, and its superblock
# and descriptors are as before. <the same>.super is the first block of the disk with the superblock of
# after, encrypted too. With it in its place, the crash came as the journal was written out.
set -euo pipefail

files="$(mktemp -d)"
trap 'rm -rf "$files"' EXIT
cp "$1" "$files/init"
# The program that times the kernel's answers, which build.sh puts beside the test program.
cp "$(dirname "$1")/cost" "$files/cost"
# And the one that says whether its memory is where it asked for it (places.c).
cp "$(dirname "$1")/places" "$files/places"
# And the one that checks a checkpoint of /data (checkpoint.c).
cp "$(dirname "$1")/checkpoint" "$files/checkpoint"
# And the one whose threads another process stops, reads and lets go of (traced.c).
cp "$(dirname "$1")/traced" "$files/traced"
# Lines of eight bytes, each its own number: 80 pages of them.
seq -f '%07g' 0 40959 > "$files/numbers.txt"
mkdir "$files/inner"
cp "$files/numbers.txt" "$files/inner/numbers.txt"
cp "$files/numbers.txt" "$files/inner/again.txt"
head -c 12288 "$files/numbers.txt" > "$files/inner/gap.txt"
truncate -s 4M "$files/ext4.img"
mkfs.ext4 -q -F -b 4096 -m 0 -O ^has_journal,^orphan_file -d "$files/inner" "$files/ext4.img"
# mkfs.ext4 would leave out a page of zeros itself, and the file would have no block there.
block="$(debugfs -R 'bmap /gap.txt 1' "$files/ext4.img" 2>/dev/null)"
[ "$block" -gt 0 ]
dd if=/dev/zero of="$files/ext4.img" bs=4096 seek="$block" count=1 conv=notrunc status=none
{ head -c 4096 /dev/zero; cat "$files/ext4.img"; } > "$files/payload.img"
cp --sparse=always "$files/payload.img" "$files/holes.img"
uv run "$(dirname "$0")/verity-tree.py" "$files/ext4.img" 7:6 "$files/tree" > "$files/checked.table"
sed 's/7:6/7:7/g' "$files/checked.table" > "$files/changed.table"
sed 's/7:6/7:8/g' "$files/checked.table" > "$files/image.table"
sed 's/7:6/7:9/g' "$files/checked.table" > "$files/lost.table"
cat "$files/payload.img" "$files/tree" > "$files/whole"
cp --sparse=always "$files/whole" "$files/checked.img"
block="$(debugfs -R 'bmap /again.txt 40' "$files/ext4.img" 2>/dev/null)"
[ "$block" -gt 0 ]
cp "$files/whole" "$files/changed.img"
printf 'x' | dd of="$files/changed.img" bs=1 seek="$(((block + 1) * 4096 + 100))" conv=notrunc status=none
dd if=/dev/zero of="$files/whole" bs=4096 seek="$((block + 1))" count=1 conv=notrunc status=none
cp --sparse=always "$files/whole" "$files/lost.img"
rm "$files/whole"
rm "$files/tree"
dd if=/dev/zero of="$files/inner/gap.txt" bs=4096 seek=1 count=1 conv=notrunc status=none
mkfs.erofs -b4096 -Enoinline_data --chunksize=4096 -T0 --all-root "$files/inner.img" "$files/inner"
{ head -c 4096 /dev/zero; cat "$files/inner.img"; } > "$files/payload.erofs"
rm -r "$files/inner" "$files/inner.img" "$files/ext4.img"
rm -f "$2"
echo "the disk is made by: $(mkfs.erofs -V 2>&1 | head -1)"
mkfs.erofs -b4096 -Enoinline_data --chunksize=4096 -T0 --all-root "$2" "$files"

rm "$files"/*
printf 'from the host\n' > "$files/first.txt"
# The first programs of clean-end.sh, mounts.sh, plain.sh, children.sh, apart.sh, walks.sh, spawns.sh, wakes.sh, filters.sh, shares.sh and shortage.sh, which build.sh puts beside the test program too.
cp "$(dirname "$1")/end" "$(dirname "$1")/mounts" "$(dirname "$1")/plain" "$(dirname "$1")/children" "$(dirname "$1")/apart" "$(dirname "$1")/walks" "$(dirname "$1")/spawns" "$(dirname "$1")/wakes" "$(dirname "$1")/filters" "$(dirname "$1")/shares" "$(dirname "$1")/shortage" "$files/"
(cd "$files" && printf 'first.txt\nend\nmounts\nplain\nchildren\napart\nwalks\nspawns\nwakes\nfilters\nshares\nshortage\n' | cpio --quiet -o -H newc -R 0:0) > "$3"
# The same with a test program that goes no further than its sixteenth check, in place of the one that the
# kernel carries: <the archive without its ending>-<how often it has a program run>.cpio, for again.sh.
for only in "$(dirname "$1")"/init-*; do
  if [ -f "$only" ]; then
    cp "$only" "$files/init"
    (cd "$files" && printf 'first.txt\ninit\n' | cpio --quiet -o -H newc -R 0:0) > "${3%.cpio}-${only##*-}.cpio"
    rm "$files/init"
  fi
done

if [ $# -ge 4 ]; then
  rm -f "$4"
  truncate -s 128M "$4"
  # Android's have no file for that list (mke2fs.conf): it begins in the superblock. A place for a file per
  # 16 KiB is as Android's too, where mkfs.ext4 gives a disk as small as this four times as many.
  mkfs.ext4 -q -F -b 4096 -i 16384 -O encrypt,verity,casefold,project,quota,^orphan_file -E encoding=utf8 "$4"
  head -c 100 /dev/zero > "$files/cut"
  printf 'write %s cut\nwrite %s longer\nwrite %s broken\nea_set /broken trusted.dsx.verity x\nea_set / trusted.dsx.contents shared/contents\n' "$files/cut" "$files/cut" "$files/cut" | debugfs -w -f /dev/stdin "$4" > /dev/null
  # The quotas count the file. e2fsck ends with 1 when it corrected something.
  e2fsck -fy "$4" > /dev/null || [ $? -eq 1 ]
  number="$(debugfs -R 'stat /cut' "$4" 2>/dev/null | sed -n 's/^Inode: *\([0-9]*\).*/\1/p')"
  [ "$number" -gt 0 ]
  longer="$(debugfs -R 'stat /longer' "$4" 2>/dev/null | sed -n 's/^Inode: *\([0-9]*\).*/\1/p')"
  [ "$longer" -gt 0 ]
  broken="$(debugfs -R 'stat /broken' "$4" 2>/dev/null | sed -n 's/^Inode: *\([0-9]*\).*/\1/p')"
  [ "$broken" -gt 0 ]
  debugfs -R 'ea_get /broken trusted.dsx.verity' "$4" 2>/dev/null | grep -q x
  grown="$files/grown"
  cp --sparse=always "$4" "$grown"
  truncate -s 256M "$grown" "$4"
  resize2fs "$grown" > /dev/null 2>&1
  debugfs -w -R "ssv last_orphan $number" "$grown" > /dev/null
  debugfs -R 'stats' "$grown" 2>/dev/null | grep -q "First orphan inode: *$number\$"
  debugfs -w -R 'feature needs_recovery' "$grown" > /dev/null
  # What the two have different goes into the journal. Past the first group it is in its place already,
  # as nothing has to be written there through the journal, and debugfs writes no such block.
  blocks=
  : > "$files/journal"
  for block in $({ cmp -l "$4" "$grown" || true; } | awk '{ print int(($1 - 1) / 4096) }' | uniq); do
    if [ "$block" -lt 32768 ]; then
      dd if="$grown" bs=4096 skip="$block" count=1 status=none >> "$files/journal"
      blocks="$blocks${blocks:+,}$block"
    else
      dd if="$grown" of="$4" bs=4096 skip="$block" seek="$block" count=1 conv=notrunc status=none
    fi
  done
  printf 'jo\njw -b %s %s\njc\n' "$blocks" "$files/journal" | debugfs -w -f /dev/stdin "$4" > /dev/null
  super="${4%.img}.super"
  dd if="$grown" of="$super" bs=4096 count=1 status=none
  # One group on the disk, and two once the journal is replayed.
  [ "$(debugfs -R stats "$4" 2>/dev/null | sed -n 's/^Block count: *//p')" = 32768 ]
  cp --sparse=always "$4" "$grown"
  e2fsck -y -E journal_only "$grown" > /dev/null || [ $? -eq 1 ]
  [ "$(debugfs -R stats "$grown" 2>/dev/null | sed -n 's/^Block count: *//p')" = 65536 ]
  printf '%x/%x' "$((number >> 12))" "$number" > "${4%.img}.cut"
  printf '%x/%x' "$((longer >> 12))" "$longer" > "${4%.img}.longer"
  printf '%x/%x' "$((broken >> 12))" "$broken" > "${4%.img}.broken"
  uv run "$(dirname "$0")/encrypt-disk.py" "$4" data "$5"
  uv run "$(dirname "$0")/encrypt-disk.py" "$super" data "$5"
fi
