package dev.rustpdf;

import android.app.Service;
import android.content.Intent;
import android.graphics.*;
import android.graphics.pdf.PdfRenderer;
import android.os.*;
import java.io.*;

// Only receives read-only descriptors. This process has no access to the app's cache.
public final class PreviewService extends Service {
    private HandlerThread thread;
    private Handler handler;
    private PdfRenderer pdf;
    private String source;
    private int remainingPages;

    @Override public void onCreate() {
        super.onCreate();
        thread=new HandlerThread("Page renderer");
        thread.start();
        handler=new Handler(thread.getLooper(), this::draw);
    }

    @Override public IBinder onBind(Intent intent) { return new Messenger(handler).getBinder(); }

    private boolean draw(Message msg) {
        Bundle request=msg.getData();
        ParcelFileDescriptor fd=request.getParcelable("fd");
        String key=request.getString("key");
        Message response=Message.obtain();
        Bitmap bitmap=null;
        try {
            int width=msg.arg2;
            if (request.getBoolean("image")) {
                BitmapFactory.Options options=new BitmapFactory.Options();
                options.inJustDecodeBounds=true;
                BitmapFactory.decodeFileDescriptor(fd.getFileDescriptor(),null,options);
                int sample=1;
                while (Math.max(options.outWidth,options.outHeight)/sample>width*2) sample*=2;
                options.inSampleSize=sample;
                options.inJustDecodeBounds=false;
                bitmap=BitmapFactory.decodeFileDescriptor(fd.getFileDescriptor(),null,options);
                if (bitmap==null) throw new IOException();
                // Match the orientation used by the Rust image loader for camera photos.
                int orientation=1;
                try {
                    androidx.exifinterface.media.ExifInterface exif=new androidx.exifinterface.media.ExifInterface(fd.getFileDescriptor());
                    orientation=exif.getAttributeInt(androidx.exifinterface.media.ExifInterface.TAG_ORIENTATION,1);
                } catch(IOException ignored) { /* No readable metadata. */ }
                if(orientation>=2 && orientation<=8) {
                    Matrix transform=new Matrix();
                    switch(orientation) {
                        case 2 -> transform.setScale(-1,1);
                        case 3 -> transform.setRotate(180);
                        case 4 -> transform.setScale(1,-1);
                        case 5 -> {transform.setRotate(90);transform.postScale(-1,1);}
                        case 6 -> transform.setRotate(90);
                        case 7 -> {transform.setRotate(-90);transform.postScale(-1,1);}
                        case 8 -> transform.setRotate(-90);
                    }
                    Bitmap original=bitmap;
                    bitmap=Bitmap.createBitmap(original,0,0,original.getWidth(),original.getHeight(),transform,true);
                    if(original!=bitmap)original.recycle();
                }
                response.arg1=1;
            } else {
                if (!key.equals(source)) {
                    closePdf();
                    long bytes=fd.getStatSize();
                    pdf=new PdfRenderer(fd);
                    // Bound native PDF renderer caches by estimated bytes per page.
                    // Sparse text documents can reuse the same renderer much longer.
                    long average=Math.max(1,bytes/pdf.getPageCount());
                    remainingPages=(int)Math.max(4,Math.min(192,(12L<<20)/average));
                    fd=null;
                    source=key;
                }
                response.arg1=pdf.getPageCount();
                try (PdfRenderer.Page page=pdf.openPage(msg.arg1)) {
                    double w=page.getWidth(),h=page.getHeight();
                    response.getData().putParcelable("points",new Point((int)w,(int)h));
                    if (w<=0 || h<=0) throw new IOException();
                    int limit=width<=300?145000:request.getInt("limit",1500000);
                    double scale=Math.min(width/w,Math.min(4096/Math.max(w,h),Math.sqrt(limit/(w*h))));
                    bitmap=Bitmap.createBitmap(Math.max(1,(int)(w*scale)),Math.max(1,(int)(h*scale)),Bitmap.Config.ARGB_8888);
                    bitmap.eraseColor(Color.WHITE);
                    page.render(bitmap,null,null,PdfRenderer.Page.RENDER_MODE_FOR_DISPLAY);
                    bitmap.setHasAlpha(false);
                }
                // A one-page scan can map a very large file. Drop it after rasterizing.
                if (response.arg1==1 || --remainingPages<=0) closePdf();
            }
            response.getData().putParcelable("bitmap",bitmap);
        } catch (SecurityException e) {
            response.getData().putString("error",Previews.PROTECTED);
        } catch (Exception | OutOfMemoryError e) {
            response.getData().putString("error","Preview unavailable. Check the document or try Repair PDF.");
        } finally {
            if (fd!=null) try {fd.close();} catch (IOException ignored) {}
        }
        try { msg.replyTo.send(response); }
        catch (RemoteException ignored) {}
        finally { if (bitmap!=null) bitmap.recycle(); }
        return true;
    }

    private void closePdf() {
        if (pdf!=null) pdf.close();
        pdf=null;
        source=null;
    }

    @Override public void onDestroy() {
        handler.post(this::closePdf);
        thread.quitSafely();
        super.onDestroy();
    }
}
