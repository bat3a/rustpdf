package dev.rustpdf;

import android.os.*;
import java.io.*;
import java.nio.file.*;
import java.util.*;
import java.util.zip.*;
import org.json.JSONArray;

final class Engine {

    private static native String run(String request);

    static void copy(InputStream in, OutputStream out) throws IOException {
        byte[] buf = new byte[65536];
        for (int n; (n = in.read(buf)) != -1;) out.write(buf, 0, n);
    }

    static int execute(Tool tool, String[] inputs, String[] args, File dest) throws Exception {
        boolean archive = tool.extension().equals("zip");
        File output = archive ? Files.createTempDirectory(dest.getParentFile().toPath(), "parts").toFile() : dest;
        try {
            if (tool == Tool.VIEW || tool == Tool.RENDER || tool == Tool.REDACT) {
                try (Document pdf = new Document(new File(inputs[0]))) {
                    if (tool == Tool.VIEW) {
                        pdf.preview(Integer.parseInt(args[0]), dest);
                        return pdf.renderer.getPageCount();
                    }
                    if (tool == Tool.RENDER) pdf.export(args, output);
                    else pdf.redact(args, output);
                }
            } else {
                String json = new JSONArray().put(tool.id()).put(output.getPath())
                        .put(new JSONArray(Arrays.asList(inputs))).put(new JSONArray(Arrays.asList(args))).toString();
                System.loadLibrary("rustpdf_mobile");
                String error = run(json);
                if (error == null || !error.isEmpty()) throw new IOException(error);
            }
            if (archive) {
                File[] parts = output.listFiles();
                if (parts == null || parts.length == 0) throw new IOException("No files to export");
                Arrays.sort(parts);
                try (ZipOutputStream zip = new ZipOutputStream(new BufferedOutputStream(new FileOutputStream(dest)))) {
                    zip.setLevel(0);
                    for (File part : parts) {
                        zip.putNextEntry(new ZipEntry(part.getName()));
                        Files.copy(part.toPath(), zip);
                        zip.closeEntry();
                        part.delete();
                    }
                }
            }
            if (dest.length() == 0) throw new IOException("No output produced");
            return 0;
        } finally {
            if (archive) clear(output);
        }
    }

    static void clear(File file) {
        File[] contents = file.listFiles();
        if (contents != null) for (File item : contents) clear(item);
        file.delete();
    }
}

