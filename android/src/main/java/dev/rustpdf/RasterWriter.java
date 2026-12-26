package dev.rustpdf;

import android.graphics.Bitmap;
import java.io.*;
import java.nio.charset.StandardCharsets;
import java.util.Locale;

// Forward-only PDF: one JPEG per page, no source objects or metadata copied.
final class RasterWriter implements Closeable {
    private final FileOutputStream out;
    private final long[] offsets;
    private int next = 1;

    RasterWriter(File file, int pages) throws IOException {
        offsets = new long[3 + pages * 4];
        out = new FileOutputStream(file);
        try {
            text("%PDF-1.5\n%âãÏÓ\n");
            object("<< /Type /Catalog /Pages 2 0 R >>\nendobj\n");
            object("<< /Type /Pages /Count " + pages + " /Kids [");
            for (int i = 0; i < pages; i++) text((3 + i * 4) + " 0 R ");
            text("] >>\nendobj\n");
        } catch (IOException e) { out.close(); throw e; }
    }

    private void text(String value) throws IOException {
        out.write(value.getBytes(StandardCharsets.ISO_8859_1));
    }

    private void object(String value) throws IOException {
        offsets[next] = out.getChannel().position();
        text(next++ + " 0 obj\n" + value);
    }

    void add(Bitmap b, int w, int h) throws IOException {
        object("<< /Type /Page /Parent 2 0 R /MediaBox [0 0 " + w + " " + h +
                "] /Resources << /XObject << /I " + (next+2) + " 0 R >> >> /Contents " + (next+1) + " 0 R >>\nendobj\n");
        String ops = "q " + w + " 0 0 " + h + " 0 0 cm /I Do Q\n";
        object("<< /Length " + ops.length() + " >>\nstream\n" + ops + "endstream\nendobj\n");
        object("<< /Type /XObject /Subtype /Image /Width " + b.getWidth() + " /Height " + b.getHeight() +
                " /ColorSpace /DeviceRGB /BitsPerComponent 8 /Filter /DCTDecode /Length " + (next+1) + " 0 R >>\nstream\n");
        long start = out.getChannel().position();
        if (!b.compress(Bitmap.CompressFormat.JPEG, 94, out)) throw new IOException("Encoding failed");
        long length = out.getChannel().position() - start;
        text("\nendstream\nendobj\n");
        object(length + "\nendobj\n");
    }

    void finish() throws IOException {
        long pos = out.getChannel().position();
        text("xref\n0 " + next + "\n0000000000 65535 f \n");
        for (int i = 1; i < next; i++) text(String.format(Locale.ROOT, "%010d 00000 n \n", offsets[i]));
        text("trailer\n<< /Size " + next + " /Root 1 0 R >>\nstartxref\n" + pos + "\n%%EOF\n");
    }

    public void close() throws IOException { out.close(); }
}
