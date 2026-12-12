#!/bin/sh
printf '%s\n' '__JJ_CALL__' >> "$JJ_ARGV_LOG"
printf '%s\n' "$@" >> "$JJ_ARGV_LOG"
exec jj "$@"
