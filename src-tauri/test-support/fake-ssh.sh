#!/bin/sh
# Stands in for ssh in the forward tests. It writes its arguments and pid beside the forward's near end, then does what
# the host names: `refuses` exits as a refused sign-in does; any other host waits, as a forward that is up does.
dir=
prev=
for arg; do
  [ "$prev" = "-L" ] && dir=$(dirname "${arg%%:*}")
  prev=$arg
  host=$arg
done
printf '%s\n' "$@" > "$dir/ssh-args"
echo $$ > "$dir/ssh-pid"
if [ "$host" = refuses ]; then
  echo "Permission denied (publickey)." >&2
  exit 255
fi
exec sleep 60
