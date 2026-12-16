#!/bin/sh
# BBEdit ▸ Scripts: sends the selected lines (or the whole document) to the
# Blastfurnace thread you last shared to. BBEdit sets the BB_DOC_* variables.
SMITHY="${BLASTFURNACE:-$(command -v blastfurnace || echo /usr/local/bin/blastfurnace)}"
if [ -n "$BB_DOC_SELSTART_LINE" ] && [ "$BB_DOC_SELSTART_LINE" != "$BB_DOC_SELEND_LINE" ]; then
  exec "$SMITHY" share file="$BB_DOC_PATH" start="$BB_DOC_SELSTART_LINE" end="$BB_DOC_SELEND_LINE"
fi
exec "$SMITHY" share file="$BB_DOC_PATH"
