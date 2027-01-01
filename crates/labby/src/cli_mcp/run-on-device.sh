# Runs one approved command on a device, for `labby cli serve`. Labby sends this
# as standard input of `sh -s` over SSH, after a line that sets
# MARK SECONDS DIRECTORY COMMAND [ARGUMENT...]: the login shell there reads none
# of them. MARK is new each time. It is printed alone right before the command
# starts, and in the last line of standard error, with how it went: `none`,
# `directory`, `slow` or `exit STATUS`. Without that line nobody knows.
PATH=/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin:/opt/homebrew/bin
mark=$1 seconds=$2 directory=$3 command=$4
shift 4
exec 3>&2
went() {
	printf '\n%s %s\n' "$mark" "$*" >&3
	exit 0
}
cd "$directory" 2>/dev/null || went directory
program=$command
case $command in
/*) ;;
*)
	# `command -v` would find what the shell has built in.
	IFS=:
	for folder in $PATH; do
		program=$folder/$command
		[ -f "$program" ] && [ -x "$program" ] && break
	done
	unset IFS
	;;
esac
[ -f "$program" ] && [ -x "$program" ] || went none
# A group of its own, so that what the command starts ends with it. macOS has no
# `setsid`, and some shells no `set -m` without a terminal.
group=setsid
command -v setsid >/dev/null 2>&1 || { group= && set -m 2>/dev/null; }
# The clock says so itself: whole seconds of `date` turn while a command runs.
slow=
trap 'slow=1' USR1
printf '%s\n' "$mark"
$group env -i LANG=C LC_ALL=C HOME="$HOME" PATH="$PATH" "$program" "$@" </dev/null 3>&- &
child=$!
# From here on only what a shell says of its jobs.
exec 2>/dev/null
end() { kill "-$1" "-$child" || kill "-$1" "$child"; }
# The connection can be gone before the command ends, so the device keeps time.
(
	sleep "$seconds"
	kill -USR1 "$$"
	end TERM
	sleep 1
	end KILL
) >/dev/null </dev/null 3>&- &
clock=$!
wait "$child"
status=$?
# The clock's word ends the wait before the command does.
[ "$slow" ] && [ "$status" -gt 128 ] && { wait "$child"; status=$?; }
kill "$clock"
kill -KILL "-$child"
[ "$status" -ne 0 ] && [ "$slow" ] && went slow
went exit "$status"
