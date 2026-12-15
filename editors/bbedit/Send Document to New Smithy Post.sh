#!/bin/sh
# BBEdit ▸ Scripts: starts a new post with this document. Set SMITHY_SPACE to
# the space id (smithy spaces lists them).
SMITHY="${SMITHY:-$(command -v smithy || echo /usr/local/bin/smithy)}"
exec "$SMITHY" share file="$BB_DOC_PATH" space="${SMITHY_SPACE:?set SMITHY_SPACE to a space id}"
