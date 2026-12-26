package dev.rustpdf;

import android.app.Service;
import android.content.Intent;
import android.os.*;

public final class JobService extends Service {
    private Messenger messenger;
    @Override public void onCreate() {
        HandlerThread thread = new HandlerThread("PDF");
        thread.start();
        messenger = new Messenger(new Handler(thread.getLooper(), msg -> {
            Bundle job = msg.getData();
            Message result = Message.obtain();
            try {
                result.arg1 = Engine.execute(Tool.valueOf(job.getString("tool")),
                        job.getStringArray("files"), job.getStringArray("args"),
                        new java.io.File(job.getString("out")));
            } catch (SecurityException e) {
                result.getData().putString("error","Protected PDF. Use Unlock PDF with its password first.");
            } catch (Exception | LinkageError | OutOfMemoryError e) {
                String detail = e.getMessage();
                result.getData().putString("error", detail == null || detail.isEmpty() || detail.length() > 400
                        ? "Unable to process this file. Check the document and available memory." : detail);
            }
            try { msg.replyTo.send(result); } catch (RemoteException ignored) {}
            return true;
        }));
    }
    @Override public IBinder onBind(Intent intent) { return messenger.getBinder(); }
    @Override public void onDestroy() {
        super.onDestroy();
        // This private process has no other components. Release native memory on unbind.
        android.os.Process.killProcess(android.os.Process.myPid());
    }
}
