package dev.rustpdf;

import android.animation.*;
import android.content.Context;
import android.graphics.*;
import android.graphics.drawable.*;
import android.util.SparseArray;
import android.view.*;
import android.widget.*;
import androidx.recyclerview.widget.*;
import java.io.File;
import java.util.*;
import java.util.function.IntConsumer;

/** A virtualized vertical document. Page positions stay anchored under the pinch focus. */
final class PageView extends RecyclerView {
    private final Previews previews;
    private final File file;
    private final int count;
    private final LinearLayoutManager layout;
    private final SparseArray<Float> ratios=new SparseArray<>();
    private final ScaleGestureDetector scale;
    private final GestureDetector taps;
    private final IntConsumer onPage;
    private final int margin;
    private final ArrayList<Mark> marks=new ArrayList<>();
    private final Paint blackout=new Paint();
    private Mark drag;
    private boolean drawing, pinching;
    private float zoom=1, pan, lastX;
    private float transientScale=1,focusX,focusY;
    Runnable tapAction;
    private int current=-1;
    private ValueAnimator animation;

    private static final class Mark {
        int page;
        RectF area;
        Mark(int page,float x,float y) {this.page=page;area=new RectF(x,y,x,y);}
    }

    public PageView(Context context) {
        this(context,new Previews(context),null,0,null,p->{});
    }

    PageView(Context context,Previews previews,File file,int count,Bitmap first,IntConsumer changed) {
        super(context);
        this.previews=previews;
        this.file=file;
        this.count=count;
        this.onPage=changed;
        ratios.put(0,first==null?1.414f:(float)first.getHeight()/first.getWidth());
        margin=Math.round(3*getResources().getDisplayMetrics().density);
        layout=new LinearLayoutManager(context) {
            @Override protected void calculateExtraLayoutSpace(State state,int[] extra) {
                super.calculateExtraLayoutSpace(state,extra);
                int ahead=Math.min(PageView.this.getHeight()/2,520);
                extra[0]=Math.max(extra[0],ahead);
                extra[1]=Math.max(extra[1],ahead);
            }
        };
        setHasFixedSize(true);
        setLayoutManager(layout);
        setItemAnimator(null);
        setItemViewCacheSize(0);
        getRecycledViewPool().setMaxRecycledViews(0,2);
        setOverScrollMode(OVER_SCROLL_IF_CONTENT_SCROLLS);
        setAdapter(new Adapter<Holder>() {
            public Holder onCreateViewHolder(ViewGroup parent,int type) { return new Holder(new Sheet()); }
            public int getItemCount() {return count;}
            public void onBindViewHolder(Holder holder,int page) {holder.sheet.bind(page);}
            public void onViewRecycled(Holder holder) {holder.sheet.release();}
        });
        addOnScrollListener(new OnScrollListener(){
            @Override public void onScrolled(RecyclerView v,int dx,int dy){ report(); }
            @Override public void onScrollStateChanged(RecyclerView v,int state) {
                if (state==SCROLL_STATE_IDLE) {report();sharpen();}
            }
        });
        scale=new ScaleGestureDetector(context,new ScaleGestureDetector.SimpleOnScaleGestureListener(){
            @Override public boolean onScale(ScaleGestureDetector s) {
                stage(zoom*transientScale*s.getScaleFactor(),s.getFocusX(),s.getFocusY());
                return true;
            }
        });
        scale.setQuickScaleEnabled(false);
        taps=new GestureDetector(context,new GestureDetector.SimpleOnGestureListener(){
            @Override public boolean onDown(MotionEvent e){ return true; }
            @Override public boolean onSingleTapConfirmed(MotionEvent event) {
                if (!isAttachedToWindow() || drawing || pinching) return false;
                Sheet sheet=(Sheet)findChildViewUnder(event.getX(),event.getY());
                if(sheet!=null && sheet.failed) {sheet.requestPixels();return true;}
                if (tapAction!=null) tapAction.run();
                return true;
            }
            @Override public boolean onDoubleTap(MotionEvent e){
                if (!drawing) animateZoom(zoom>1.05f?1:2.4f,e.getX(),e.getY());
                return true;
            }
        });
    }

    private int getWidthForPage() {
        return Math.max(1,(getWidth()>0?getWidth():getResources().getDisplayMetrics().widthPixels)-2*margin);
    }
    private float width() {return getWidthForPage()*zoom;}
    private float left() {return margin-pan;}
    private float clampPan(float value) {return Math.max(0,Math.min(value,width()-getWidth()+2*margin));}

    private void report() {
        View child=findChildViewUnder(getWidth()/2f,getHeight()/2f);
        int p=child==null?layout.findFirstVisibleItemPosition():getChildAdapterPosition(child);
        if (!canScrollVertically(1) && canScrollVertically(-1)) p=count-1;
        if (p>=0 && current!=p) {
            current=p;
            onPage.accept(p);
        }
    }
    int page() {return Math.max(current,0);}
    void jump(int p) {
        if (p<0 || p>=count) return;
        stopScroll();
        layout.scrollToPositionWithOffset(p,0);
        post(this::report);
    }

    // Keep pinch frames off the RecyclerView layout path. Reflow once at gesture end.
    private void stage(float value,float x,float y) {
        transientScale=Math.max(1,Math.min(5,value))/zoom;
        focusX=x;focusY=y;
        invalidate();
    }
    @Override protected void dispatchDraw(Canvas canvas) {
        if(transientScale==1) {super.dispatchDraw(canvas);return;}
        int save=canvas.save();
        canvas.scale(transientScale,transientScale,focusX,focusY);
        super.dispatchDraw(canvas);
        canvas.restoreToCount(save);
    }
    private void commitScale() {
        float value=zoom*transientScale;
        transientScale=1;
        resize(value,focusX,focusY);
        invalidate();
        sharpen();
    }
    private void resize(float value,float x,float y) {
        float next=Math.max(1,Math.min(5,value));
        if (next==zoom) return;
        View anchor=findChildViewUnder(x,y);
        if (anchor==null) anchor=layout.findViewByPosition(page());
        float factor=next/zoom;
        zoom=next;
        pan=clampPan((pan+x-margin)*factor-x+margin);
        if (anchor!=null) {
            int top=Math.round(y-(y-anchor.getTop())*factor);
            layout.scrollToPositionWithOffset(getChildAdapterPosition(anchor),top);
        }
        for (int i=0;i<getChildCount();i++) getChildAt(i).requestLayout();
        requestLayout();
    }

    void fit() {animateZoom(1,getWidth()/2f,getHeight()/2f);}
    private void animateZoom(float to,float x,float y) {
        if (animation!=null) animation.cancel();
        if (!ValueAnimator.areAnimatorsEnabled()) {resize(to,x,y);sharpen();return;}
        animation=ValueAnimator.ofFloat(zoom,to);
        animation.setDuration(190);
        animation.addUpdateListener(a->stage((float)a.getAnimatedValue(),x,y));
        animation.addListener(new AnimatorListenerAdapter(){
            @Override public void onAnimationEnd(Animator a){commitScale();}
        });
        animation.start();
    }

    private void sharpen() {
        for (int i=0;i<getChildCount();i++) ((Sheet)getChildAt(i)).requestPixels();
    }
    @Override protected void onSizeChanged(int w,int h,int oldW,int oldH) {
        super.onSizeChanged(w,h,oldW,oldH);
        pan=clampPan(pan);
        post(this::sharpen);
    }

    void drawing(boolean value) {drawing=value;stopScroll();}
    void undo() {if (!marks.isEmpty()) marks.remove(marks.size()-1); redraw();}
    String[] marks() {
        String[] result=new String[marks.size()];
        int i=0;
        for (Mark mark:marks) {
            RectF r=mark.area;
            result[i++]=mark.page+","+r.left+","+r.top+","+r.right+","+r.bottom;
        }
        return result;
    }
    private void redraw() {
        for (int i=0;i<getChildCount();i++) getChildAt(i).invalidate();
    }
    private float unit(float n) {return Math.min(1,Math.max(0,n));}
    private boolean mark(MotionEvent e) {
        if (e.getActionMasked()==MotionEvent.ACTION_DOWN) {
            Sheet sheet=(Sheet)findChildViewUnder(e.getX(),e.getY());
            if (sheet==null || sheet.bitmap==null) return true;
            drag=new Mark(sheet.index,unit((e.getX()-left())/width()),
                    unit((e.getY()-sheet.getTop()-margin)/(sheet.getHeight()-margin)));
        } else if (drag!=null) {
            View v=layout.findViewByPosition(drag.page);
            if (v==null || e.getActionMasked()==MotionEvent.ACTION_CANCEL) drag=null;
            else {
                drag.area.right=unit((e.getX()-left())/width());
                drag.area.bottom=unit((e.getY()-v.getTop()-margin)/(v.getHeight()-margin));
                if (e.getActionMasked()==MotionEvent.ACTION_UP) {
                    drag.area.sort();
                    if (!drag.area.isEmpty()) marks.add(drag);
                    drag=null;
                }
            }
            redraw();
        }
        return true;
    }

    @Override public boolean dispatchTouchEvent(MotionEvent e) {
        if (!isEnabled()) return false;
        int action=e.getActionMasked();
        if (action==MotionEvent.ACTION_DOWN) {
            if (animation!=null) animation.cancel();
            lastX=e.getX();
            pinching=false;
        }
        if (e.getPointerCount()>1 && !pinching) {
            pinching=true;
            drag=null;
            redraw();
            stopScroll();
            MotionEvent cancel=MotionEvent.obtain(e);
            cancel.setAction(MotionEvent.ACTION_CANCEL);
            super.dispatchTouchEvent(cancel);
            taps.onTouchEvent(cancel);
            cancel.recycle();
        }
        scale.onTouchEvent(e);
        if (pinching) {
            if (action==MotionEvent.ACTION_UP || action==MotionEvent.ACTION_CANCEL) commitScale();
            return true;
        }
        if (drawing) return mark(e);
        taps.onTouchEvent(e);
        if (action==MotionEvent.ACTION_MOVE && zoom>1) {
            pan=clampPan(pan+lastX-e.getX());
            lastX=e.getX();
            redraw();
        }
        return super.dispatchTouchEvent(e);
    }

    private final class Holder extends ViewHolder {
        final Sheet sheet;
        Holder(Sheet sheet) {super(sheet);this.sheet=sheet;}
    }

    private final class Sheet extends View {
        private final Paint paint=new Paint(Paint.FILTER_BITMAP_FLAG|Paint.ANTI_ALIAS_FLAG);
        private final RectF rect=new RectF();
        private Bitmap bitmap;
        private int index, requested;
        private boolean failed;
        private String placeholder;
        Sheet() {
            super(PageView.this.getContext());
            setLayoutParams(new RecyclerView.LayoutParams(-1,-2));
            paint.setTextSize(15*getResources().getDisplayMetrics().density);
            paint.setTextAlign(Paint.Align.CENTER);
        }
        void release() {previews.cancel(this);bitmap=null;requested=0;failed=false;}
        void bind(int p) {
            release();index=p;
            placeholder="Page "+(p+1);
            setContentDescription(placeholder);
            requestLayout();
            requestPixels();
        }
        void requestPixels() {
            int screen=getWidthForPage();
            // At fit width each page is decoded only once, including during flings.
            int px=(int)Math.min(previews.maxWidth,screen*zoom);
            if (getScrollState()==SCROLL_STATE_SETTLING && zoom>1) px=Math.min(px,screen);
            if (requested>=px) return;
            requested=px;
            failed=false;
            previews.load(this,file,index,px,(b,n,error)->{
                if (b!=null) {
                    bitmap=b;
                    Point points=previews.dimensions(file,index);
                    float ratio=points==null?(float)b.getHeight()/b.getWidth():(float)points.y/points.x;
                    float old=ratios.get(index,ratios.get(0));
                    ratios.put(index,ratio);
                    if (Math.abs(old-ratio)*width()>=1) requestLayout();
                } else {
                    failed=true;
                    requested=0;
                    placeholder=getResources().getString(R.string.render_failed);
                }
                invalidate();
            });
        }
        @Override protected void onMeasure(int w,int h) {
            float ratio=ratios.get(index,ratios.get(0));
            setMeasuredDimension(MeasureSpec.getSize(w),margin+Math.max(1,Math.round(width()*ratio)));
        }
        @Override protected void onDraw(Canvas c) {
            rect.set(left(),margin,left()+width(),getHeight());
            paint.setColor(Color.WHITE);
            if(bitmap==null || bitmap.hasAlpha()) c.drawRect(rect,paint);
            if (bitmap!=null) c.drawBitmap(bitmap,null,rect,paint);
            else {
                paint.setColor(0xff656583);
                c.drawText(placeholder,getWidth()/2f,getHeight()/2f,paint);
            }
            if (marks.isEmpty() && drag==null) return;
            c.save();
            c.translate(rect.left,rect.top);c.scale(rect.width(),rect.height());
            for (Mark m:marks) if (m.page==index) c.drawRect(m.area,blackout);
            if (drag!=null && drag.page==index) {
                rect.set(drag.area);rect.sort();c.drawRect(rect,blackout);
            }
            c.restore();
        }
    }
}
