package dev.rustpdf;

import android.content.Context;
import android.graphics.*;
import android.graphics.pdf.PdfDocument;
import android.os.Debug;
import androidx.test.platform.app.InstrumentationRegistry;
import java.io.*;
import java.nio.file.Files;
import java.util.*;
import java.util.zip.ZipFile;
import org.junit.*;
import org.junit.runner.RunWith;
import org.junit.runners.Parameterized;
import static org.junit.Assert.*;

@RunWith(Parameterized.class)
public class DocumentTest {
    @Parameterized.Parameters(name = "{0}")
    public static Tool[] tools() { return Tool.values(); }
    private final Tool tool;
    private File dir, input, image;
    public DocumentTest(Tool tool) { this.tool=tool; }

    @Before public void prepare() throws Exception {
        Context context=InstrumentationRegistry.getInstrumentation().getTargetContext();
        dir=Files.createTempDirectory(context.getCacheDir().toPath(),"test").toFile();
        input=new File(dir,"test.pdf");
        image=new File(dir,"mark.png");
        Bitmap mark=Bitmap.createBitmap(80,60,Bitmap.Config.ARGB_8888);
        mark.eraseColor(Color.GREEN);
        try (OutputStream out=new FileOutputStream(image)) {
            assertTrue(mark.compress(Bitmap.CompressFormat.PNG,100,out));
        }
        PdfDocument pdf=new PdfDocument();
        try (OutputStream out=new FileOutputStream(input)) {
            for (int i=0;i<3;i++) {
                PdfDocument.Page page=pdf.startPage(new PdfDocument.PageInfo.Builder(400,600,i+1).create());
                Canvas canvas=page.getCanvas();
                canvas.drawColor(i==1?Color.RED:Color.BLUE);
                canvas.drawBitmap(mark,10,10,null);
                Paint p=new Paint();
                p.setTextSize(20);
                p.setColor(Color.WHITE);
                canvas.drawText("RustPDF sample "+i,10,120,p);
                pdf.finishPage(page);
            }
            pdf.writeTo(out);
        } finally { pdf.close(); mark.recycle(); }
    }

    @After public void clean() { if (dir!=null) Engine.clear(dir); }

    @Test public void export() throws Exception {
        String pdf=input.getPath(), png=image.getPath();
        String[] inputs=switch(tool) {
            case IMAGES -> new String[]{png};
            case MERGE,OVERLAY,COMPARE -> new String[]{pdf,pdf};
            case SIGN -> new String[]{pdf,png};
            default -> new String[]{pdf};
        };
        String[] args=switch(tool) {
            case VIEW -> new String[]{"1"};
            case ORGANIZE -> new String[]{"2:90,1"};
            case MERGE -> new String[]{"1-2;1"};
            case EXTRACT,REMOVE -> new String[]{"2"};
            case BOOKMARKS -> new String[]{"1 Intro\n2 Results"};
            case PROTECT -> new String[]{"demo","owner","Allow","Allow","Deny"};
            case UNLOCK -> new String[]{"demo"};
            case REDACT -> new String[]{"1,0.25,0.25,0.75,0.75"};
            case METADATA -> new String[]{"Sample","Author","","","",""};
            default -> Arrays.stream(tool.fields).map(field -> field.contains("=")?
                    field.split("=",2)[1].split("/")[0]:"").toArray(String[]::new);
        };
        if (tool==Tool.UNLOCK) {
            File locked=new File(dir,"locked.pdf");
            Engine.execute(Tool.PROTECT,inputs,new String[]{"demo","owner","Allow","Allow","Allow"},locked);
            inputs[0]=locked.getPath();
        }
        File out=new File(dir,"output."+tool.extension());
        long start=System.nanoTime();
        int count=Engine.execute(tool,inputs,args,out);
        android.util.Log.i("RustPDFTest",tool+" ms="+(System.nanoTime()-start)/1000000+" PSS KiB="+Debug.getPss());
        assertTrue(out.length()>0);
        if (tool==Tool.SIGN) {
            Bitmap second=Bitmap.createBitmap(80,60,Bitmap.Config.ARGB_8888);
            second.eraseColor(Color.YELLOW);
            try(OutputStream stream=new FileOutputStream(image)) {
                assertTrue(second.compress(Bitmap.CompressFormat.PNG,100,stream));
            }
            second.recycle();
            File twice=new File(dir,"twice.pdf");
            Engine.execute(tool,new String[]{out.getPath(),image.getPath()},
                    new String[]{"1","100","100","80"},twice);
            try(Document signed=new Document(twice)) {
                File check=new File(dir,"signed.png");
                signed.preview(0,check);
                Bitmap result=BitmapFactory.decodeFile(check.getPath());
                // Allow minor RGB changes from image compression and PDF rendering.
                int first=result.getPixel(result.getWidth()*2/3,result.getHeight()*5/6);
                assertTrue(Color.green(first)>245 && Color.red(first)<10 && Color.blue(first)<10);
                int edge=result.getPixel(result.getWidth()-4,4);
                assertTrue(Color.red(edge)>245 && Color.green(edge)>245 && Color.blue(edge)<10);
                result.recycle();
            }
        }
        if (tool==Tool.VIEW) {
            assertEquals(3,count);
            Bitmap b=BitmapFactory.decodeFile(out.getPath());
            assertEquals(Color.RED,b.getPixel(b.getWidth()/2,b.getHeight()/2));
            b.recycle();
        } else if (tool==Tool.PROTECT) {
            try (Document ignored=new Document(out)) { fail("Expected encrypted PDF"); }
            catch (SecurityException | IOException expected) {}
        } else if (tool.extension().equals("zip")) {
            try (ZipFile zip=new ZipFile(out)) {
                if (tool==Tool.EMBEDDED) assertTrue(zip.size()>0);
                else assertEquals(3,zip.size());
            }
        } else if (tool.extension().equals("pdf")) {
            try (Document copy=new Document(out)) {
                int expected=switch(tool) {
                    case ORGANIZE,REMOVE,SHEET -> 2;
                    case EXTRACT,IMAGES -> 1;
                    default -> 3;
                };
                assertEquals(expected,copy.renderer.getPageCount());
                File check=new File(dir,"check.png");
                copy.preview(tool==Tool.REDACT?1:0,check);
                Bitmap b=BitmapFactory.decodeFile(check.getPath());
                int center=b.getPixel(b.getWidth()/2,b.getHeight()/2);
                if (tool==Tool.REDACT) assertTrue(Color.red(center)<10 && Color.blue(center)<10);
                if (tool==Tool.EXTRACT || tool==Tool.ORGANIZE) assertTrue(Color.red(center)>230);
                if (tool==Tool.ROTATE || tool==Tool.ORGANIZE) assertTrue(b.getWidth()>b.getHeight());
                b.recycle();
            }
        } else {
            String text=new String(Files.readAllBytes(out.toPath()),java.nio.charset.StandardCharsets.UTF_8);
            assertTrue(text.contains(tool==Tool.TEXT?"Page 1":"First PDF"));
        }
    }
}
