#!/usr/bin/env bash
# Generate a small tagged test library with ffmpeg (sine tones).
# Usage: scripts/make-test-library.sh <outdir> [seconds-per-track] [audiobook-outdir]
set -euo pipefail
OUT=${1:?outdir}; SECS=${2:-20}; BOOKS=${3:-}
mkdir -p "$OUT"
gen() { # path title artist album albumartist genre year track ext extra-metadata...
  local path=$1 title=$2 artist=$3 album=$4 aa=$5 genre=$6 year=$7 track=$8; shift 8
  mkdir -p "$(dirname "$path")"
  local freq=$(( 220 + (RANDOM % 600) ))
  local meta=(-metadata "title=$title" -metadata "artist=$artist" -metadata "album=$album"
              -metadata "genre=$genre" -metadata "date=$year" -metadata "track=$track")
  [ -n "$aa" ] && meta+=(-metadata "album_artist=$aa")
  ffmpeg -loglevel error -y -f lavfi -i "sine=frequency=$freq:duration=$SECS:sample_rate=44100" \
     -ac 2 "${meta[@]}" "$@" "$path"
}
cover() { ffmpeg -loglevel error -y -f lavfi -i "color=c=$2:s=600x600:d=1" -frames:v 1 "$1/cover.jpg"; }

for i in 1 2 3 4 5; do gen "$OUT/Aurora Lane/Northern Lights/0$i - Track $i.flac" "Northern Song $i" "Aurora Lane" "Northern Lights" "" "Pop" 2019 $i; done
cover "$OUT/Aurora Lane/Northern Lights" teal
for i in 1 2 3 4; do gen "$OUT/Aurora Lane/Second Wind/0$i.mp3" "Wind $i" "Aurora Lane" "Second Wind" "" "Pop" 2021 $i -b:a 192k; done
cover "$OUT/Aurora Lane/Second Wind" orange
for i in 1 2 3; do gen "$OUT/Basalt/Heavy Stones/0$i.ogg" "Stone $i" "Basalt" "Heavy Stones" "" "Metal" 2015 $i -c:a libvorbis -metadata ITUNESADVISORY=1; done
for i in 1 2 3; do gen "$OUT/Basalt/Clean Cuts/0$i.flac" "Cut $i" "Basalt" "Clean Cuts" "" "Metal" 2016 $i; done
gen "$OUT/Basalt/Clean Cuts/04.flac" "Cut 4 (Explicit)" "Basalt" "Clean Cuts" "" "Metal" 2016 4
for i in 1 2 3; do gen "$OUT/Coral/Tidal/0$i.m4a" "Tide $i" "Coral" "Tidal" "" "Jazz" 2010 $i -c:a aac -b:a 160k; done
for i in 1 2; do gen "$OUT/Coral/Opus Works/0$i.opus" "Opus $i" "Coral" "Opus Works" "" "Jazz" 2023 $i -c:a libopus; done
gen "$OUT/Compilations/Summer Mix/CD1/01.flac" "Sunny" "Aurora Lane" "Summer Mix" "Various Artists" "Pop" 2020 1 -metadata compilation=1
gen "$OUT/Compilations/Summer Mix/CD1/02.flac" "Rocky" "Basalt" "Summer Mix" "Various Artists" "Metal" 2020 2 -metadata compilation=1
gen "$OUT/Compilations/Summer Mix/CD2/01.flac" "Wavy" "Coral" "Summer Mix" "Various Artists" "Jazz" 2020 1 -metadata compilation=1 -metadata disc=2
gen "$OUT/Loose/untagged.wav" "" "" "" "" "" "" ""
gen "$OUT/Hires/Dune/01.flac" "High Dune" "Dune Ensemble" "Dune" "" "Classical" 2022 1 -af aresample=96000 -sample_fmt s32 -metadata composer="J. Composer"
# A synced-lyrics sidecar for one song
printf '[ar:Aurora Lane]\n[00:01.00]First line of the song\n[00:04.50]Second line\n[00:08.00]Third line\n' > "$OUT/Aurora Lane/Northern Lights/01 - Track 1.lrc"
if [ -n "$BOOKS" ]; then
  for i in 1 2 3 4; do gen "$BOOKS/A. A. Milne/Winnie-the-Pooh/Part $i.mp3" "Chapter $i" "A. A. Milne" "Winnie-the-Pooh" "A. A. Milne" "Audiobook" 1926 $i -b:a 64k; done
  for i in 1 2; do gen "$BOOKS/Mick Herron/Slow Horses/0$i.m4a" "Slow Horses part $i" "Mick Herron" "Slow Horses" "Mick Herron" "Audiobook" 2010 $i -c:a aac -b:a 64k; done
fi
echo "done: $(find "$OUT" ${BOOKS:+"$BOOKS"} -type f | wc -l) files"
