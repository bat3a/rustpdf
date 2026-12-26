package dev.rustpdf;

import android.content.*;
import android.graphics.*;
import android.os.*;
import android.util.LruCache;
import java.io.*;
import java.util.*;

final class Previews implements ServiceConnection {
    static final String PROTECTED="This PDF is protected. Use Unlock PDF first.";
    interface Callback { void ready(Bitmap bitmap,int pages,String error); }
    private static final class Request {
        final File file;
        final int page,width;
        final Callback callback;
        Request(File file,int page,int width,Callback callback) {
            this.file=file;this.page=page;this.width=width;this.callback=callback;
        }
        String key() { return file.getName()+":"+page+":"+width; }
    }

    private final Context context;
    private final Map<Object,Request> requests=new LinkedHashMap<>();
    private final LruCache<String,Point> sizes=new LruCache<>(256);
    Point dimensions(File file,int p) {return sizes.get(file.getName()+":"+p);}
    private final Map<File,Integer> counts=new HashMap<>();
    private final Handler main=new Handler(Looper.getMainLooper());
    private final LruCache<String,Bitmap> cache;
    final int maxWidth;
    void trim() {cache.evictAll();}
    private Messenger remote;
    private boolean bound;
    private Request active;
    private Object target;

    Previews(Context context) {
        this.context=context;
        android.app.ActivityManager manager=context.getSystemService(android.app.ActivityManager.class);
        android.app.ActivityManager.MemoryInfo memory=new android.app.ActivityManager.MemoryInfo();
        manager.getMemoryInfo(memory);
        boolean small=manager.isLowRamDevice() || memory.totalMem<=(2200L<<20) || manager.getMemoryClass()<=160;
        maxWidth=small?1280:1920;
        int limit=(int)Math.min((small?8L:14L)<<20,Runtime.getRuntime().maxMemory()/10);
        cache=new LruCache<String,Bitmap>(Math.max(1,limit)) {
            @Override protected int sizeOf(String key,Bitmap b) {return b.getByteCount();}
        };
    }
    int count(File file) { return counts.getOrDefault(file,0); }
    void cancel(Object view) { requests.remove(view); }
    void load(Object view,File file,int page,int width,Callback callback) {
        Request request=new Request(file,page,width,callback);
        requests.put(view,request);
        Bitmap hit=cache.get(request.key());
        if(hit!=null && (!file.getName().endsWith(".pdf") || dimensions(file,page)!=null)) {
            main.post(()->{
                if(requests.remove(view,request))callback.ready(hit,count(file),null);
            });
            return;
        }
        if(active!=null)return;
        main.removeCallbacks(pump);
        main.post(pump);
    }

    private final Runnable pump=this::next;
    private final Runnable timeout=()->fail("The preview took too long. Retry when the device is less busy.");
    private void next() {
        if (active!=null || requests.isEmpty()) return;
        target=requests.keySet().iterator().next();
        Request req=requests.get(target);
        Bitmap cached=cache.get(req.key());
        if (cached!=null && (req.file.getName().endsWith(".pdf") ? dimensions(req.file,req.page)!=null : true)) {
            requests.remove(target);
            req.callback.ready(cached,count(req.file),null);
            main.post(pump);
            return;
        }
        if (remote==null) {
            if (!bound) {
                bound=context.bindService(new Intent(context,PreviewService.class),this,Context.BIND_AUTO_CREATE);
                if (!bound) fail("Cannot start the preview service.");
                else main.postDelayed(timeout,20000);
            }
            return;
        }
        active=req;
        Message request=Message.obtain();
        request.arg1=req.page;
        request.arg2=req.width;
        request.getData().putInt("limit",maxWidth==1280?1500000:2400000);
        request.replyTo=new Messenger(new Handler(Looper.getMainLooper(),reply->{
            if (active!=req) return true;
            main.removeCallbacks(timeout);
            active=null;
            Bitmap bitmap=reply.getData().getParcelable("bitmap");
            String problem=reply.getData().getString("error");
            if (bitmap!=null) {
                bitmap.prepareToDraw();
                cache.put(req.key(),bitmap);
                counts.put(req.file,reply.arg1);
                Point points=reply.getData().getParcelable("points");
                if(points!=null) sizes.put(req.file.getName()+":"+req.page,points);
            }
            boolean deliver=requests.remove(target,req);
            target=null;
            if(deliver)req.callback.ready(bitmap,reply.arg1,problem);
            main.post(pump);
            return true;
        }));
        try (ParcelFileDescriptor fd=ParcelFileDescriptor.open(req.file,ParcelFileDescriptor.MODE_READ_ONLY)) {
            request.getData().putParcelable("fd",fd);
            request.getData().putString("key",req.file.getName());
            request.getData().putBoolean("image",!req.file.getName().endsWith(".pdf"));
            remote.send(request);
            // The PDF decoder may need to read an entire full-resolution JPEG.
            main.postDelayed(timeout,req.file.length()>=(32L<<20)?90000:45000);
        } catch (IOException | RemoteException e) { fail("Unable to read the preview."); }
    }

    private void fail(String reason) {
        List<Request> waiting=new ArrayList<>(requests.values());
        clear();
        for (Request req:waiting) req.callback.ready(null,0,reason);
    }
    void clear() {
        main.removeCallbacksAndMessages(null);
        active=null;
        target=null;
        requests.clear();
        sizes.evictAll();
        counts.clear();
        cache.evictAll();
        if (bound) context.unbindService(this);
        remote=null;
        bound=false;
    }
    @Override public void onServiceConnected(ComponentName name,IBinder binder) {
        main.removeCallbacks(timeout);
        remote=new Messenger(binder);
        next();
    }
    @Override public void onServiceDisconnected(ComponentName name) { fail("The document preview stopped."); }
    @Override public void onBindingDied(ComponentName name) { fail("The document preview stopped."); }
}
