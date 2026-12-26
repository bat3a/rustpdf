package dev.rustpdf;

import android.content.Context;
import android.graphics.*;
import android.view.*;

/** Coordinates are normalized to the visible page. Output units match the Rust engine. */
final class PlacementView extends View {
    private final Bitmap page, stamp;
    private final float w,h,density;
    private final Paint paint=new Paint(Paint.ANTI_ALIAS_FLAG|Paint.FILTER_BITMAP_FLAG);
    private final RectF paper=new RectF(),region=new RectF(),box=new RectF();
    private float dx,dy;
    private int corner;
    private float span,startWidth;
    private Runnable onResize;

    int maxWidth() {
        return Math.max(1,(int)Math.min(2000,Math.min(w,h*stamp.getWidth()/stamp.getHeight())));
    }

    int widthPoints() {return Math.round(region.width()*w);}

    void onResize(Runnable listener) {onResize=listener;}

    void resize(float requested) {
        float width=limit(Math.round(requested),Math.min(20,maxWidth()),maxWidth());
        if(width==widthPoints())return;
        float cx=region.centerX(),cy=region.centerY();
        region.set(0,0,width/w,width*stamp.getHeight()/stamp.getWidth()/h);
        move(cx-region.width()/2,cy-region.height()/2);
        if(onResize!=null)onResize.run();
        postInvalidateOnAnimation();
    }

    private float distance(MotionEvent event) {
        return (float)Math.hypot(event.getX(1)-event.getX(0),event.getY(1)-event.getY(0));
    }

    public PlacementView(Context context) {
        this(context,Bitmap.createBitmap(1,1,Bitmap.Config.ARGB_8888),new Point(612,792),null,new int[4]);
    }

    PlacementView(Context context, Bitmap page, Point points, Bitmap stamp, int[] values) {
        super(context);
        this.page=page;this.stamp=stamp;
        density=getResources().getDisplayMetrics().density;
        w=points.x; h=points.y;
        if (stamp==null) {
            region.set(values[3]/w,values[0]/h,1-values[1]/w,1-values[2]/h);
            if (region.width()*w<22 || region.height()*h<22) region.set(.1f,.1f,.9f,.9f);
        } else {
            float width=Math.min(Math.max(20,values[3]),maxWidth());
            float rw=width/w,rh=width*stamp.getHeight()/stamp.getWidth()/h;
            region.set(0,0,rw,rh);
            move(values[1]/100f*(1-rw),(1-values[2]/100f)*(1-rh));
        }
        setContentDescription(stamp==null?"Drag corners to crop":"Tap or drag to place signature. Pinch to resize.");
    }

    private static float limit(float x,float low,float high) {return Math.max(low,Math.min(x,high));}
    private void move(float x,float y) {
        region.offsetTo(limit(x,0,1-region.width()),limit(y,0,1-region.height()));
    }

    @Override protected void onDraw(Canvas c) {
        float scale=Math.min((getWidth()-24*density)/w,(getHeight()-24*density)/h);
        if (scale<=0) return;
        float x=(getWidth()-w*scale)/2,y=(getHeight()-h*scale)/2;
        paper.set(x,y,x+w*scale,y+h*scale);
        paint.setStyle(Paint.Style.FILL);
        paint.setColor(Color.WHITE);
        c.drawBitmap(page,null,paper,paint);
        box.set(x+region.left*paper.width(),y+region.top*paper.height(),
                x+region.right*paper.width(),y+region.bottom*paper.height());
        if(stamp!=null) c.drawBitmap(stamp,null,box,paint);
        else {
            c.save();c.clipOutRect(box);c.drawColor(0x88252140);c.restore();
        }
        paint.setStyle(Paint.Style.STROKE);
        paint.setStrokeWidth(density*2);
        paint.setColor(0xff6441ee);
        c.drawRect(box,paint);
        if(stamp==null) {
            paint.setStyle(Paint.Style.FILL);
            c.drawCircle(box.left,box.top,density*7,paint);
            c.drawCircle(box.right,box.top,density*7,paint);
            c.drawCircle(box.left,box.bottom,density*7,paint);
            c.drawCircle(box.right,box.bottom,density*7,paint);
        }
    }

    @Override public boolean onTouchEvent(MotionEvent e) {
        if (paper.isEmpty()) return false;
        float x=(e.getX()-paper.left)/paper.width(),y=(e.getY()-paper.top)/paper.height();
        int action=e.getActionMasked();
        if(action==MotionEvent.ACTION_CANCEL)return true;
        if(stamp!=null && e.getPointerCount()>1) {
            if(action==MotionEvent.ACTION_POINTER_UP) {
                int next=e.getActionIndex()==0?1:0;
                dx=(e.getX(next)-paper.left)/paper.width()-region.left;
                dy=(e.getY(next)-paper.top)/paper.height()-region.top;
                span=0;
            } else if(action==MotionEvent.ACTION_POINTER_DOWN || span==0) {
                span=distance(e);
                startWidth=widthPoints();
            } else resize(startWidth*distance(e)/span);
            return true;
        }
        if (action==MotionEvent.ACTION_DOWN) {
            if(stamp!=null && !paper.contains(e.getX(),e.getY()))return false;
            dx=x-region.left;dy=y-region.top;
            if (!region.contains(x,y)) { dx=region.width()/2;dy=region.height()/2; }
            corner=(x<region.centerX()?1:0)|(y<region.centerY()?2:0);
        }
        if (stamp!=null) move(x-dx,y-dy);
        else {
            if ((corner&1)!=0) region.left=limit(x,0,region.right-23/w);
            else region.right=limit(x,region.left+23/w,1);
            if ((corner&2)!=0) region.top=limit(y,0,region.bottom-23/h);
            else region.bottom=limit(y,region.top+23/h,1);
        }
        invalidate();
        if(e.getActionMasked()==MotionEvent.ACTION_UP) performClick();
        return true;
    }

    @Override public boolean performClick() {super.performClick();return true;}

    int[] values(int pageNumber) {
        if (stamp==null) return new int[]{Math.round(region.top*h),Math.round((1-region.right)*w),
                Math.round((1-region.bottom)*h),Math.round(region.left*w)};
        return new int[]{pageNumber,Math.round(limit(region.left/Math.max(.00001f,1-region.width()),0,1)*100),
                Math.round(limit((1-region.bottom)/Math.max(.00001f,1-region.height()),0,1)*100),
                Math.round(region.width()*w)};
    }
}
