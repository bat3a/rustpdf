"""Create deterministic test PDFs in the specified directory. Requires PyMuPDF."""
from pathlib import Path
import sys
import fitz

dest = Path(sys.argv[1])
dest.mkdir(exist_ok=True)
with fitz.open() as text, fitz.open() as scans:
    for i in range(2500):
        page = text.new_page(width=612,height=792)
        page.insert_text((32,45), f"Reading benchmark   /   {i+1:04}", fontsize=19)
        page.insert_text((32,75),"\n".join(f"{j:02}   The quick brown fox jumps over the lazy dog.   Page {i+1}   Sample {i*j+31}" for j in range(1,46)),fontsize=10)
        if i < 120:
            pix = page.get_pixmap(dpi=300,colorspace=fitz.csGRAY)
            target = scans.new_page(width=612,height=792)
            target.insert_image(target.rect,stream=pix.tobytes("jpeg",jpg_quality=90))
            if i%11==9: target.set_rotation(90)
            del pix
    text.save(dest/"Long.pdf",deflate=True)
    scans.save(dest/"Scans.pdf")
# Optional original scan from the US National Archives, no pixel changes.
jpg=dest/"Declaration_Pg1of1_AC.jpg"
if jpg.is_file():
    with fitz.open() as doc:
        img=fitz.open(jpg)
        p=doc.new_page(width=612,height=612*img[0].rect.height/img[0].rect.width)
        p.insert_image(p.rect,filename=str(jpg))
        doc.save(dest/"Archive.pdf")
