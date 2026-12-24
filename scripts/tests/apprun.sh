#!/bin/sh
# Runs the AppRun of scripts/package-linux.sh with a stand-in program and stand-in dialog tools.
# Linux only; stdin, stdout and stderr of AppRun are not a terminal here.
# APPRUN_SH="busybox sh" runs it with that shell and busybox's tools.
set -u
ROOT=$(cd "$(dirname "$0")/../.." && pwd)
T=$(mktemp -d)
trap 'rm -rf "$T"' EXIT
APPDIR=$T/appdir
mkdir -p "$APPDIR/usr/lib/sharpcut" "$T/tools" "$T/base"
sed -n "/<<'RUN'$/,/^RUN$/p" "$ROOT/scripts/package-linux.sh" | sed '1d;$d' >"$APPDIR/AppRun"
chmod 755 "$APPDIR/AppRun"
APPRUN_SH=${APPRUN_SH:-/bin/sh}
for tool in sh dirname readlink mktemp mkfifo tee cat sed rm sleep kill; do
	case $APPRUN_SH in
	busybox*) path=$(command -v busybox) ;;
	*) path=$(command -v "$tool") ;;
	esac
	ln -sf "$path" "$T/base/$tool"
done
[ "$APPRUN_SH" = /bin/sh ] || ln -sf "$(command -v "${APPRUN_SH%% *}")" "$T/base/${APPRUN_SH%% *}"
# AppRun's folders: each run must leave none.
mkdir "$T/tmp"
left() { ls "$T/tmp"; }

# What the program does is in $MODE.
cat >"$APPDIR/usr/lib/sharpcut/sharpcut" <<'APP'
#!/bin/sh
up() { : >"$SHARPCUT_WINDOW_MARK"; exec 2>&3 3>&-; }
case $MODE in
fail) echo "error: \$(touch $HOME/pwned) <b> & --x" >&2; exit 7 ;;
dash) echo "--help" >&2; exit 1 ;;
silent) exit 132 ;;
ok) exit 0 ;;
later) up; echo "after the window" >&2; exit 3 ;;
term) trap 'echo stopped >&2; exit 0' TERM; up; : >"$HOME/ready"; while :; do sleep 0.1; done ;;
args) printf '%s\n' "$#" "$@"; echo "mark=${SHARPCUT_WINDOW_MARK:-none}" >&2; exit 5 ;;
esac
APP
chmod 755 "$APPDIR/usr/lib/sharpcut/sharpcut"

for tool in zenity kdialog notify-send; do
	printf '#!/bin/sh\necho %s >>"$HOME/shown"\nfor a; do printf "[%%s]\\n" "$a" >>"$HOME/shown"; done\n' "$tool" >"$T/tools/$tool"
	chmod 755 "$T/tools/$tool"
done

failed=0
check() {
	if [ "$2" = "$3" ]; then
		echo "ok: $1"
	else
		printf 'FAIL: %s\n  got:  %s\n  want: %s\n' "$1" "$2" "$3"
		failed=1
	fi
}
# run <mode> <tools, space separated> [arguments]
run() {
	mode=$1 tools=$2
	shift 2
	rm -rf "$T/home" "$T/path"
	mkdir "$T/home" "$T/path"
	for tool in $tools; do cp "$T/tools/$tool" "$T/path/"; done
	env -i HOME="$T/home" TMPDIR="$T/tmp" MODE="$mode" PATH="$T/path:$T/base" $APPRUN_SH "$APPDIR/AppRun" "$@" \
		</dev/null >"$T/out" 2>"$T/err"
	code=$?
	[ -z "$(left)" ] || check "$mode leaves no folder" "$(left)" ""
	shown=$(cat "$T/home/shown" 2>/dev/null)
}
ALL="zenity kdialog notify-send"

run fail "$ALL"
message="error: \$(touch $T/home/pwned) <b> & --x"
escaped="error: \$(touch $T/home/pwned) &lt;b&gt; &amp; --x"
check "exit code" "$code" 7
check "printed" "$(cat "$T/err")" "$message"
check "zenity first" "$shown" "zenity
[--error]
[--no-markup]
[--title=SharpCut]
[--text=$message]"
check "nothing run from the text" "$(ls "$T/home")" shown

run fail "kdialog notify-send"
check "then kdialog" "$shown" "kdialog
[--title]
[SharpCut]
[--error=<qt><pre style=\"white-space: pre-wrap\">$escaped</pre></qt>]"

run fail notify-send
check "then notify-send" "$shown" "notify-send
[-u]
[critical]
[--]
[SharpCut]
[$escaped]"

run fail ""
check "no tool: printed, code kept" "$code $(cat "$T/err")" "7 $message"

run dash notify-send
check "text like an option" "$shown" "notify-send
[-u]
[critical]
[--]
[SharpCut]
[--help]"

run silent zenity
check "no output" "$code $(echo "$shown" | tail -1)" "132 [--text=exit status 132]"

run ok "$ALL"
check "success shows nothing" "$code:$shown" "0:"

run later "$ALL"
check "failure after the window shows nothing" "$code:$shown" "3:"
check "printed after the window" "$(cat "$T/err")" "after the window"

for flag in --version --help --list-presets --export --export-smoke; do
	run args "$ALL" "$flag" "a b"
	check "command line $flag" "$code:$shown:$(cat "$T/out" "$T/err")" "5::2
$flag
a b
mark=none"
done

run args zenity "a b" '*'
check "arguments reach the program" "$code:$(cat "$T/out")" "5:2
a b
*"

# mkfifo fails after the folder was made: the program runs all the same.
rm -f "$T/base/mkfifo"
printf '#!%s\nexit 1\n' /bin/sh >"$T/base/mkfifo"
chmod 755 "$T/base/mkfifo"
run fail zenity
check "no pipe: the program runs, no dialog, no folder" "$code:$shown:$(left)" "7::"
rm "$T/base/mkfifo"
ln -s "$(command -v mkfifo)" "$T/base/mkfifo"

# The terminal case needs one: script(1) gives it.
if command -v script >/dev/null; then
	rm -rf "$T/home" "$T/path"
	mkdir "$T/home" "$T/path"
	cp "$T/tools/zenity" "$T/path/"
	env -i HOME="$T/home" MODE=fail PATH="$T/path:$T/base" \
		"$(command -v script)" -qec "$APPRUN_SH '$APPDIR/AppRun'" /dev/null >/dev/null 2>&1
	check "from a terminal" "$?:$(cat "$T/home/shown" 2>/dev/null)" "7:"
else
	echo "SKIPPED: from a terminal (no script)"
fi

# A logout signals AppRun: the program gets it and ends as it likes.
for signal in TERM INT HUP; do
	[ "$signal" = HUP ] && sed -i 's/^term) trap \(.*\) TERM; up/term) trap \1 TERM HUP; up/' "$APPDIR/usr/lib/sharpcut/sharpcut"
	rm -rf "$T/home"
	mkdir "$T/home"
	# A background job ignores INT, and so would AppRun: env gives it the default back.
	env --default-signal=INT -i HOME="$T/home" TMPDIR="$T/tmp" MODE=term PATH="$T/base" "$(command -v setsid)" -w $APPRUN_SH "$APPDIR/AppRun" </dev/null >/dev/null 2>"$T/err" &
	n=0
	while [ ! -e "$T/home/ready" ] && [ "$n" -lt 100 ]; do
		sleep 0.1
		n=$((n + 1))
	done
	pid=$(pgrep -f "^$APPRUN_SH $APPDIR/AppRun")
	kill -"$signal" "$pid"
	wait $!
	check "SIG$signal reaches the program" "$?:$(cat "$T/err"):$(left)" "0:stopped:"
done

exit "$failed"
