#!/bin/sh
# faxd, and beside it a loop that makes a PDF of each fax once it has ended
# (its <id>.txt no longer says RECEIVING): <id>.tif -> <id>.pdf. faxd now
# writes the PDF itself (with colour pages); this is for a fax it did not.
#   run.sh --listen 127.0.0.1:9320 --dir /fax --id SoftFax
DIR=/fax
prev=
for a in "$@"; do [ "$prev" = --dir ] && DIR=$a; prev=$a; done
(
    while sleep 5; do
        for tif in "$DIR"/*.tif; do
            [ -e "$tif" ] || continue
            id=${tif%.tif}
            [ -e "$id.pdf" ] && continue
            grep -q '^status=RECEIVING' "$id.txt" 2>/dev/null && continue
            tiffcp -c g4 "$tif" "$id.g4.tif" 2>/dev/null \
                && tiff2pdf -o "$id.pdf.part" "$id.g4.tif" 2>/dev/null \
                && mv "$id.pdf.part" "$id.pdf"
            rm -f "$id.g4.tif" "$id.pdf.part"
        done
    done
) &
exec /opt/faxd/faxd "$@"
