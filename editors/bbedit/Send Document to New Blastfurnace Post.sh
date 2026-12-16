#!/bin/sh
# BBEdit ▸ Scripts: starts a new post with this document. Set BLASTFURNACE_SPACE to
# the space id (blastfurnace spaces lists them).
SMITHY="${BLASTFURNACE:-$(command -v blastfurnace || echo /usr/local/bin/blastfurnace)}"
exec "$SMITHY" share file="$BB_DOC_PATH" space="${BLASTFURNACE_SPACE:?set BLASTFURNACE_SPACE to a space id}"
