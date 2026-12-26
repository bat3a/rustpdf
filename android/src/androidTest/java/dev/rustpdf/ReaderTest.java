package dev.rustpdf;

import android.app.Instrumentation;
import android.content.*;
import android.graphics.*;
import android.os.SystemClock;
import android.view.*;
import android.widget.TextView;
import androidx.test.platform.app.InstrumentationRegistry;
import org.junit.Test;
import java.io.File;
import static org.junit.Assert.*;

public class ReaderTest {
    private final Instrumentation instrumentation=InstrumentationRegistry.getInstrumentation();
    private final Context context=instrumentation.getTargetContext();

    private static void fingers(View reader,long down,int dt,int action,float span) {
        int n=span==0?1:2;
        MotionEvent.PointerProperties[] props=new MotionEvent.PointerProperties[n];
        MotionEvent.PointerCoords[] coords=new MotionEvent.PointerCoords[n];
        for(int i=0;i<n;i++) {
            props[i]=new MotionEvent.PointerProperties();
            props[i].id=i;
            props[i].toolType=MotionEvent.TOOL_TYPE_FINGER;
            coords[i]=new MotionEvent.PointerCoords();
            coords[i].x=360+(i==0?-1:1)*span/2;
            coords[i].y=350;
            coords[i].pressure=1;
        }
        MotionEvent event=MotionEvent.obtain(down,down+dt,action,n,props,coords,0,0,1,1,0,0,
                InputDevice.SOURCE_TOUCHSCREEN,0);
        reader.dispatchTouchEvent(event);
        event.recycle();
    }

    private static void draw(PageView page) {
        page.measure(View.MeasureSpec.makeMeasureSpec(720,View.MeasureSpec.EXACTLY),
                View.MeasureSpec.makeMeasureSpec(1000,View.MeasureSpec.EXACTLY));
        page.layout(0,0,720,1000);
    }

    @Test public void pinchEnlargesPage() {
        instrumentation.runOnMainSync(()->{
            Previews previews=new Previews(context);
            try {
                Bitmap stub=Bitmap.createBitmap(50,72,Bitmap.Config.ARGB_8888);
                PageView reader=new PageView(context,previews,new File(context.getCacheDir(),"fixture.pdf"),120,stub,i->{});
                draw(reader);
                int initial=reader.getChildAt(0).getHeight();
                long t=SystemClock.uptimeMillis();
                fingers(reader,t,0,0,0);
                fingers(reader,t,20,MotionEvent.ACTION_POINTER_DOWN|256,180);
                for(int step=1;step<=8;step++) {
                    fingers(reader,t,20+step*20,MotionEvent.ACTION_MOVE,180+step*50);
                    draw(reader);
                }
                fingers(reader,t,200,MotionEvent.ACTION_POINTER_UP|256,580);
                fingers(reader,t,210,MotionEvent.ACTION_UP,0);
                draw(reader);
                assertTrue("Pinch should enlarge the page",reader.getChildAt(0).getHeight()>initial*1.4f);
                assertTrue(reader.getChildCount()<6);
            } finally {previews.clear();}
        });
    }

    @Test public void doubleTapAndPlacement() throws Exception {
        Previews previews=new Previews(context);
        int[] before={0};
        PageView[] view=new PageView[1];
        instrumentation.runOnMainSync(()->{
            Bitmap page=Bitmap.createBitmap(100,150,Bitmap.Config.ARGB_8888);
            Bitmap signature=Bitmap.createBitmap(100,50,Bitmap.Config.ARGB_8888);
            Point points=new Point(400,600);
            int[] margins={10,20,30,40};
            PlacementView crop=new PlacementView(context,page,points,null,margins);
            assertArrayEquals(margins,crop.values(1));
            int[] position={3,75,10,140};
            PlacementView mark=new PlacementView(context,page,points,signature,position);
            assertArrayEquals(position,mark.values(3));
            mark.layout(0,0,480,700);
            mark.draw(new Canvas(Bitmap.createBitmap(480,700,Bitmap.Config.ARGB_8888)));
            long t=SystemClock.uptimeMillis();
            MotionEvent down=MotionEvent.obtain(t,t,0,65,70,0);
            mark.dispatchTouchEvent(down);
            down.recycle();
            assertTrue(mark.values(3)[1]<position[1]);
            assertTrue(mark.values(3)[2]>position[2]);
            fingers(mark,t,20,MotionEvent.ACTION_POINTER_DOWN|256,80);
            fingers(mark,t,40,MotionEvent.ACTION_MOVE,160);
            assertEquals(280,mark.widthPoints());
            int[] beforeLift=mark.values(3);
            fingers(mark,t,60,MotionEvent.ACTION_POINTER_UP|256,160);
            assertArrayEquals(beforeLift,mark.values(3));
            mark.resize(9999);
            assertEquals(400,mark.values(3)[3]);
            mark.resize(0);
            assertEquals(20,mark.values(3)[3]);
            Bitmap tall=Bitmap.createBitmap(10,100,Bitmap.Config.ARGB_8888);
            PlacementView portrait=new PlacementView(context,page,points,tall,position);
            assertEquals(60,portrait.values(3)[3]);
            PageView reader=new PageView(context,previews,new File(context.getCacheDir(),"fixture.pdf"),12,page,i->{});
            view[0]=reader;
            draw(reader);
            before[0]=reader.getChildAt(0).getHeight();
            fingers(reader,t,0,0,0);
            fingers(reader,t,20,1,0);
            fingers(reader,t+100,0,0,0);
            fingers(reader,t+100,20,1,0);
            previews.clear();
        });
        SystemClock.sleep(450);
        instrumentation.runOnMainSync(()->{
            draw(view[0]);
            assertTrue("Double tap zoom",view[0].getChildAt(0).getHeight()>before[0]*1.5f);
            previews.clear();
        });
    }

    private static View find(View view,String text) {
        if (view instanceof TextView && ((TextView)view).getText().toString().equals(text)) return view;
        if (view instanceof ViewGroup) {
            ViewGroup group=(ViewGroup)view;
            for(int i=0;i<group.getChildCount();i++) {
                View match=find(group.getChildAt(i),text);
                if (match!=null)return match;
            }
        }
        return null;
    }

    @Test public void openToolScreens() {
        MainActivity a=(MainActivity)instrumentation.startActivitySync(
                new Intent(context,MainActivity.class).addFlags(Intent.FLAG_ACTIVITY_NEW_TASK));
        try {
            instrumentation.runOnMainSync(()->{
                View root=a.findViewById(android.R.id.content);
                find(root,"View all").performClick();
                for(Tool tool:Tool.values()) {
                    View label=find(root,tool.title);
                    assertNotNull(tool.title,label);
                    assertTrue(((View)label.getParent()).performClick());
                    assertNotNull(tool.title,find(root,tool.description));
                    a.getOnBackPressedDispatcher().onBackPressed();
                }
            });
        } finally {instrumentation.runOnMainSync(a::finish);}
    }
}
