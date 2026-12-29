#!/bin/bash
# Compares an FFmpeg program with scripts/ffmpeg-full-lists (<system>-*.txt: what only that system has); prints what is missing.
# Usage: scripts/ffmpeg-parity.sh <ffmpeg program> <windows|macos|linux> <x86_64|aarch64>
set -euo pipefail
export LC_ALL=C
[ $# -eq 3 ] || { sed -n '3s/^# //p' "$0" >&2; exit 2; }
FFMPEG=$1
OS=$2
ARCH=$3
LISTS=$(cd "$(dirname "$0")" && pwd)/ffmpeg-full-lists

ABSENT=" "
absent() { # reason names...
	shift
	ABSENT="$ABSENT$* "
}

not_windows() {
	absent "Media Foundation is Windows only" \
		aac_mf ac3_mf av1_mf h264_mf hevc_mf mp3_mf
	absent "Direct3D is Windows only" \
		av1_d3d12va h264_d3d12va hevc_d3d12va deinterlace_d3d12 mestimate_d3d12 scale_d3d12 scale_d3d11 \
		d3d11va d3d12va dxva2
	absent "screen and camera capture through Windows interfaces" \
		ddagrab gfxcapture dshow gdigrab vfwcap
}
no_intel() { # reason
	absent "$1" \
		qsv av1_qsv h264_qsv hevc_qsv mjpeg_qsv mpeg2_qsv vc1_qsv vp8_qsv vp9_qsv vvc_qsv \
		deinterlace_qsv hstack_qsv overlay_qsv scale_qsv vpp_qsv vstack_qsv xstack_qsv
}
case $OS-$ARCH in
windows-x86_64) ;;
windows-aarch64) no_intel "Intel's libvpl is for x64 only" ;;
linux-x86_64) not_windows ;;
linux-aarch64)
	not_windows
	no_intel "Intel's libvpl is for x64 only"
	;;
macos-*)
	not_windows
	no_intel "no Intel driver interface on macOS"
	absent "VAAPI is not on macOS" \
		vaapi av1_vaapi h264_vaapi hevc_vaapi mjpeg_vaapi mpeg2_vaapi vp8_vaapi vp9_vaapi \
		deinterlace_vaapi denoise_vaapi drawbox_vaapi hstack_vaapi overlay_vaapi pad_vaapi procamp_vaapi \
		scale_vaapi sharpness_vaapi tonemap_vaapi transpose_vaapi vstack_vaapi xstack_vaapi
	absent "no NVIDIA driver on macOS" \
		cuda av1_nvenc h264_nvenc hevc_nvenc av1_cuvid h264_cuvid hevc_cuvid mjpeg_cuvid mpeg1_cuvid mpeg2_cuvid \
		mpeg4_cuvid vc1_cuvid vp8_cuvid vp9_cuvid bilateral_cuda bwdif_cuda chromakey_cuda colorspace_cuda \
		hwupload_cuda overlay_cuda pad_cuda scale_cuda thumbnail_cuda yadif_cuda
	absent "no AMD AMF driver on macOS" \
		amf av1_amf h264_amf hevc_amf vp9_amf sr_amf vpp_amf vsrc_amf
	;;
*) echo "unknown system: $OS $ARCH" >&2; exit 2 ;;
esac

names() { # kind
	"$FFMPEG" -hide_banner -v error "-$1" | tr -d '\r' | case $1 in
	decoders | encoders) sed '1,/^ --*$/d' | cut -c9- | awk 'NF { print $1 }' ;;
	demuxers | muxers) sed '1,/^ --*$/d' | cut -c6- | awk 'NF { print $1 }' ;;
	filters) sed '1,/^ *--*$/d' | cut -c5- | awk 'NF { print $1 }' ;;
	protocols) awk '/^Input:/ { d = "input"; next } /^Output:/ { d = "output"; next } d && NF { print d, $1 }' ;;
	hwaccels | bsfs) sed 1d | awk 'NF { print $1 }' ;;
	esac | sort -u
}

missing=0
for kind in decoders encoders demuxers muxers filters protocols hwaccels bsfs; do
	[ -s "$LISTS/$kind.txt" ] || { echo "no list of $kind in $LISTS" >&2; exit 2; }
	have=$(names "$kind") || have=
	[ -n "$have" ] || { echo "no $kind from $FFMPEG" >&2; exit 2; }
	while read -r name; do
		case $ABSENT in *" $name "*) continue ;; esac
		echo "missing in $kind: $name"
		missing=$((missing + 1))
	done < <(cat "$LISTS/$kind.txt" "$LISTS/$OS-$kind.txt" 2>/dev/null | sort -u | comm -23 - <(echo "$have"))
done
[ "$missing" -eq 0 ] || { echo "$missing missing" >&2; exit 1; }
echo "nothing missing"
