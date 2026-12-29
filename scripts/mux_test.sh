#!/bin/bash
# Checks the MP4 writer with real H.264/HEVC + B-frames. usage: mux_test.sh <runner> <test exe>
set -e
D=$(mktemp -d)
for c in h264:libx264 hevc:libx265; do
  n=${c%%:*}
  ffmpeg -v error -f lavfi -i testsrc2=s=640x360:r=60:d=2 -pix_fmt yuv420p -c:v ${c##*:} -preset fast -bf 2 "$D/$n.mp4" 2>/dev/null
  ffmpeg -v error -i "$D/$n.mp4" -c copy -bsf:v ${n}_mp4toannexb -f rawvideo "$D/$n.bin" -c copy -bsf:v ${n}_mp4toannexb -enc_time_base 1/60 -f framecrc "$D/$n.raw"
  # framecrc timestamps are in the stream's time base; convert to frame numbers
  awk -F, '/^#tb/{split($0,a,"/"); tb=a[2]} /^#/{next} {printf "%s,%d,%d,1,%s\n",$1,($2*60+($2<0?-tb/2:tb/2))/tb,($3*60+tb/2)/tb,$5}' "$D/$n.raw" > "$D/$n.txt"
done
CLIPPLUS_MUXTEST="Z:${D//\//\\}" "$1" "$2" mux_external >/dev/null
for n in h264 hevc; do
  a=$(ffmpeg -v error -i "$D/$n.mp4" -map 0:v -f framemd5 - | grep -v '^#' | awk -F, '{print $6}' | md5sum)
  b=$(ffmpeg -v error -i "$D/${n}_out.mp4" -map 0:v -f framemd5 - | grep -v '^#' | awk -F, '{print $6}' | md5sum)
  [ "$a" = "$b" ] && echo "$n: all frames identical" || { echo "$n: MISMATCH"; exit 1; }
  ffprobe -v error -show_entries stream=codec_name,codec_tag_string,avg_frame_rate,start_time,duration,nb_frames:stream_tags=handler_name -of compact "$D/${n}_out.mp4"
done
rm -rf "$D"
