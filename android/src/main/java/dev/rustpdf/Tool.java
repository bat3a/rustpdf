package dev.rustpdf;

import java.util.*;

enum Tool {
    VIEW("View PDF", "Scroll to read, pinch to zoom or double-tap a page."),
    ORGANIZE("Organize PDFs", "Choose Organize to drag, rotate or remove pages. You can also type the order below.", "Page order|3:90,1,2"),
    MERGE("Merge PDF", "Add PDFs in order. Separate optional ranges with a semicolon, one range per file.", "Ranges|1-3;2,4"),
    SPLIT("Split PDF", "Save the parts together in a ZIP. Use 1 for individual pages. Size is approximate.", "Split by=Pages/Kilobytes/Bookmarks", "#Amount=1"),
    EXTRACT("Extract PDF pages", "Choose the pages to keep.", "Pages|1-3,5"),
    REMOVE("Remove PDF pages", "Choose pages to delete. This does not securely redact content.", "Pages|1-3,5"),
    SORT("Sort PDF pages", "Reorder the whole document.", "Order=Reverse/Odd first/Even first"),
    ROTATE("Rotate PDF pages", "Rotate clockwise. Leave pages blank for all.", "Pages|1-3,5", "Degrees=90/180/270"),
    SHEET("Pages per sheet", "Combine pages for printing.", "Pages per sheet=2/4"),

    IMAGES("Images to PDF", "Add JPEG, PNG or WebP files in order.", "Paper=Original/A4/Letter", "#Margin in points=0"),
    EMBEDDED("Extract PDF images", "Save supported embedded images in a ZIP."),
    RENDER("PDF to images", "Export pages in a ZIP. Images are limited to 4 megapixels each.", "Format=PNG/JPEG", "#DPI=144", "Pages|All pages"),
    TEXT("PDF to text", "Extract selectable text to a TXT file. Scans need OCR first."),
    WATERMARK("Add watermark", "Optionally add an image instead of text.", "Text=CONFIDENTIAL","Pages|All pages","#Opacity %=25","#Angle=38","#Font size=46","Position=Center/Tile/Top left/Top right/Bottom left/Bottom right","Color hex=737373"),
    NUMBERS("Add page numbers", "Leave pages blank for all.", "Pages|All pages","Position=Bottom center/Bottom left/Bottom right/Top center/Top left/Top right","Format=1/Page 1/1 of N","#Start=1","#Font size=12","#Margin in points=24"),
    OVERLAY("PDF overlay", "Choose the base PDF first, then a PDF to place on top."),

    SIGN("Sign PDF", "Place a signature image. This is a visual mark only.", "#Page=1","#From left %=75","#From bottom %=10","#Width in points=140"),
    PROTECT("Protect PDF", "Encrypt with AES-256. Permission settings depend on the reader.", "!Open password","!Owner password","Printing=Allow/Deny","Copying=Allow/Deny","Editing=Allow/Deny"),
    UNLOCK("Unlock PDF", "Use the document password to save an unlocked copy.", "!Password"),
    REDACT("Redact PDF", "Tap Mark, then drag over each area to remove. The entire copy becomes JPEG images without selectable text. Verify all marks before sharing."),
    FLATTEN("Flatten PDF", "Remove interactive behavior. Check form fields and annotations in the saved copy."),
    CLEAN("Remove metadata", "Clear document information, XMP and PieceInfo. Visible content stays intact."),

    COMPRESS("Compress PDF", "Use 0 to disable resizing or the approximate size target.", "#JPEG quality=78","#Max image edge in pixels=1600","#Target KB=0","Metadata=Keep/Remove"),
    WEB("Web optimize PDF", "Compress PDF streams for smaller transfers."),
    CROP("Crop PDF", "Trim edges in points. Cropping only hides content.", "#Top=18","#Right=18","#Bottom=18","#Left=18"),
    REPAIR("Repair PDF", "Rebuild the document structure where possible."),
    COMPARE("Compare PDFs", "Save a text report of page counts, sizes, versions and stream differences."),
    METADATA("Edit metadata", "Replace the document information. Blank fields clear those values.", "Title","Author","Subject","Keywords","Creator","Producer"),
    BOOKMARKS("Edit bookmarks", "Replace the outline. Enter a page number and title on each line.", "+Bookmarks|1 Introduction\n3 Results"),
    RESIZE("Change page size", "Scale each page to fit the selected paper.", "Paper=A4/Letter");

    final String title, description;
    final String[] fields;
    Tool(String title, String description, String... fields) {
        this.title = title;
        this.description = description;
        this.fields = fields;
    }
    boolean multiple() { return this == MERGE || this == IMAGES; }
    boolean image(int index) { return this == IMAGES || (index > 0 && (this == SIGN || this == WATERMARK)); }
    int minFiles() { return this == MERGE || this == OVERLAY || this == SIGN || this == COMPARE ? 2 : 1; }
    int maxFiles() { return multiple() ? 100 : this == WATERMARK ? 2 : minFiles(); }
    String extension() {
        return switch (this) {
            case SPLIT, EMBEDDED, RENDER -> "zip";
            case TEXT, COMPARE -> "txt";
            default -> "pdf";
        };
    }
    String id() { return name().toLowerCase(Locale.ROOT); }
}
