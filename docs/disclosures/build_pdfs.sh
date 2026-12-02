#!/bin/sh
# Build the upload PDFs from the disclosure Markdown (pandoc + xelatex).
# ANON=1 ./build_pdfs.sh builds anonymous copies into pdf_anon/ (author "Anonymous", no PDF
# creator metadata naming a person).
cd "$(dirname "$0")"
OUT=pdf
AUTHOR_ARGS=""
if [ "${ANON:-0}" = 1 ]; then
  OUT=pdf_anon
  AUTHOR_ARGS="-M author=Anonymous -M pdfauthor=Anonymous"
fi
mkdir -p "$OUT"
cat > /tmp/disclosure_header.tex <<'H'
\lstset{basicstyle=\ttfamily\footnotesize,breaklines=true,breakatwhitespace=false,columns=fullflexible,keepspaces=true,frame=none,extendedchars=true,literate={µ}{{\textmu}}1 {±}{{$\pm$}}1 {→}{{$\rightarrow$}}1 {≤}{{$\le$}}1 {≥}{{$\ge$}}1 {×}{{$\times$}}1 {·}{{$\cdot$}}1 {−}{{-}}1 {≈}{{$\approx$}}1 {…}{{...}}1 {—}{{---}}1 {–}{{--}}1 {↔}{{$\leftrightarrow$}}1 {←}{{$\leftarrow$}}1 {Δ}{{$\Delta$}}1 {°}{{$^\circ$}}1 {÷}{{$\div$}}1 {α}{{$\alpha$}}1 {β}{{$\beta$}}1 {λ}{{$\lambda$}}1 {π}{{$\pi$}}1 {‖}{{$\|$}}1 {≡}{{$\equiv$}}1}
\usepackage{textcomp}
H
for f in [0-9][0-9]_*.md; do
  pandoc "$f" -o "$OUT/${f%.md}.pdf" --pdf-engine=xelatex -H /tmp/disclosure_header.tex $AUTHOR_ARGS \
    -V geometry:margin=2.2cm -V mainfont="Helvetica Neue" -V monofont="Menlo" -V fontsize=10pt \
    --listings || echo "FAILED: $f"
done
ls -la "$OUT"
