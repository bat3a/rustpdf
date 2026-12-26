package dev.rustpdf;

import android.graphics.*;
import android.graphics.pdf.PdfRenderer;
import android.os.ParcelFileDescriptor;
import java.io.*;
import java.util.*;

final class Document implements Closeable {
    final PdfRenderer renderer;

    Document(File file) throws IOException {
        ParcelFileDescriptor fd = ParcelFileDescriptor.open(file, ParcelFileDescriptor.MODE_READ_ONLY);
        try {
            renderer = new PdfRenderer(fd);
        } catch (Exception e) {
            fd.close();
            throw e;
        }
        if (renderer.getPageCount() == 0) {
            renderer.close();
            throw new IOException("Empty PDF");
        }
    }

    private Bitmap render(PdfRenderer.Page page, int dpi, int pixels) {
        int width = page.getWidth(), height = page.getHeight();
        if (width < 1 || height < 1) throw new IllegalArgumentException("Invalid page size");
        double scale = Math.min(Math.min(dpi / 72., 4096. / Math.max(width, height)),
                Math.sqrt(pixels / ((double) width * height)));
        Bitmap b = Bitmap.createBitmap(Math.max(1, (int)(width * scale)),
                Math.max(1, (int)(height * scale)), Bitmap.Config.ARGB_8888);
        b.eraseColor(Color.WHITE);
        page.render(b, null, null, PdfRenderer.Page.RENDER_MODE_FOR_DISPLAY);
        return b;
    }

    private void write(int index, int dpi, int limit, Bitmap.CompressFormat format, File file) throws IOException {
        try (PdfRenderer.Page page = renderer.openPage(index);
             OutputStream out = new FileOutputStream(file)) {
            Bitmap b = render(page, dpi, limit);
            try {
                if (!b.compress(format, 92, out)) throw new IOException("Image encoding failed");
            } finally { b.recycle(); }
        }
    }

    void preview(int index, File file) throws IOException {
        write(index, 180, 1_500_000, Bitmap.CompressFormat.PNG, file);
    }

    void export(String[] args, File dir) throws IOException {
        boolean png = args[0].equals("PNG");
        int dpi = Integer.parseInt(args[1]);
        if (dpi < 72 || dpi > 300) throw new IOException("Choose 72 to 300 DPI");
        int count = renderer.getPageCount();
        BitSet pages = new BitSet();
        if (args[2].trim().isEmpty()) pages.set(0, count);
        else for (String part : args[2].split(",", -1)) {
            String[] ends = part.trim().split("-", 2);
            int first = Integer.parseInt(ends[0].trim());
            int last = Integer.parseInt(ends[ends.length - 1].trim());
            if (first < 1 || last < first || last > count) throw new IOException("Invalid page range");
            pages.set(first - 1, last);
        }
        for (int i = pages.nextSetBit(0); i >= 0; i = pages.nextSetBit(i + 1)) {
            File file = new File(dir, String.format(Locale.ROOT, "page-%05d.", i + 1) + (png ? "png" : "jpg"));
            write(i, dpi, 4_000_000, png ? Bitmap.CompressFormat.PNG : Bitmap.CompressFormat.JPEG, file);
        }
    }

    // Each mark is relative to the displayed page, including its original rotation.
    void redact(String[] marks, File output) throws IOException {
        if (marks.length == 0) throw new IOException("Mark an area first");
        Map<Integer,List<RectF>> boxes = new HashMap<>();
        for (String mark : marks) {
            String[] values = mark.split(",");
            int page = Integer.parseInt(values[0]);
            RectF rect = new RectF(Float.parseFloat(values[1]),Float.parseFloat(values[2]),
                    Float.parseFloat(values[3]),Float.parseFloat(values[4]));
            if (page < 0 || page >= renderer.getPageCount() ||
                    !(rect.left >= 0 && rect.top >= 0 && rect.right <= 1 && rect.bottom <= 1
                    && rect.width() > 0 && rect.height() > 0)) throw new IOException("Invalid redaction");
            boxes.computeIfAbsent(page, k -> new ArrayList<>()).add(rect);
        }
        Paint paint = new Paint();
        paint.setColor(Color.BLACK);
        try (RasterWriter writer = new RasterWriter(output, renderer.getPageCount())) {
            for (int i = 0; i < renderer.getPageCount(); i++) {
                try (PdfRenderer.Page page = renderer.openPage(i)) {
                    Bitmap b = render(page, 160, 3_000_000);
                    try {
                        Canvas canvas = new Canvas(b);
                        for (RectF r : boxes.getOrDefault(i, Collections.emptyList())) {
                            canvas.drawRect((float)Math.floor(r.left*b.getWidth())-2,
                                    (float)Math.floor(r.top*b.getHeight())-2,
                                    (float)Math.ceil(r.right*b.getWidth())+2,
                                    (float)Math.ceil(r.bottom*b.getHeight())+2, paint);
                        }
                        writer.add(b, page.getWidth(), page.getHeight());
                    } finally { b.recycle(); }
                }
            }
            writer.finish();
        }
    }

    public void close() { renderer.close(); }
}
