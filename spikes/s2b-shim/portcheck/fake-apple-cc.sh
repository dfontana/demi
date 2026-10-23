#!/bin/sh
# check-only stand-in for Apple clang: claim to be clang, emit empty objects; nothing is linked.
for a in "$@"; do case "$a" in -E|*detect_compiler_family.c) echo '"clang"'; exit 0;; esac; done
for a in "$@"; do [ "$prev" = -o ] && : > "$a"; case "$a" in -Fo*) : > "${a#-Fo}";; esac; prev=$a; done
exit 0
