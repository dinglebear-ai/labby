# Runs one approved command on a device, for `labby cli serve`. Labby sends this
# as standard input of `sh -s -- COMMAND SECONDS [ARGUMENT...]` over SSH.
# Exits with 97 when the device has no such command and with 98 at the deadline.
PATH=/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin:/opt/homebrew/bin
command=$1 seconds=$2
shift 2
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
[ -f "$program" ] && [ -x "$program" ] || exit 97
started=$(date +%s)
env -i LANG=C LC_ALL=C HOME="$HOME" PATH="$PATH" "$program" "$@" </dev/null &
child=$!
# The connection can be gone before the command ends, so the device keeps time.
(
	sleep "$seconds"
	kill "$child"
	sleep 1
	kill -9 "$child"
) >/dev/null 2>&1 </dev/null &
clock=$!
wait "$child"
status=$?
kill "$clock" 2>/dev/null
[ "$status" -ne 0 ] && [ $(($(date +%s) - started)) -ge "$seconds" ] && exit 98
exit "$status"
