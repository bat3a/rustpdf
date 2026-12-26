package dev.rustpdf;

import android.content.Context;
import android.view.*;
import android.widget.*;
import java.util.function.IntConsumer;

/** The thumb follows the finger. Only the final selection rebuilds the screen. */
final class SlidingTabs extends FrameLayout {
    final View thumb;
    final LinearLayout items;
    private final IntConsumer choose;
    private final int selected,slop;
    private float start,slot;
    private boolean sliding;

    public SlidingTabs(Context context) {this(context,0,index->{},0);}

    SlidingTabs(Context context,int selected,IntConsumer choose,int inset) {
        super(context);
        this.choose=choose;
        this.selected=selected;
        slop=ViewConfiguration.get(context).getScaledTouchSlop();
        setPadding(inset,inset,inset,inset);
        thumb=new View(context);
        items=new LinearLayout(context);
        addView(thumb,0,0);
        addView(items,-1,-2);
    }

    @Override protected void onLayout(boolean changed,int l,int t,int r,int b) {
        super.onLayout(changed,l,t,r,b);
        slot=items.getWidth()/3f;
        thumb.layout(items.getLeft(),items.getTop(),items.getLeft()+Math.round(slot),items.getBottom());
        if(!sliding)thumb.setTranslationX(visual(selected)*slot);
    }

    private int visual(int index) {return getLayoutDirection()==LAYOUT_DIRECTION_RTL?2-index:index;}

    void select(int index) {
        thumb.animate().cancel();
        thumb.animate().translationX(visual(index)*slot).setDuration(115).withEndAction(()->{
            if(isAttachedToWindow() && index!=selected)choose.accept(index);
        }).start();
    }

    @Override public boolean onInterceptTouchEvent(MotionEvent event) {
        if(event.getActionMasked()==MotionEvent.ACTION_DOWN) {
            thumb.animate().cancel();
            start=event.getX();
            sliding=false;
        }
        if(event.getActionMasked()==MotionEvent.ACTION_MOVE && Math.abs(event.getX()-start)>slop) {
            sliding=true;
            return true;
        }
        return false;
    }

    @Override public boolean performClick() {
        super.performClick();
        return items.getChildCount()>selected && items.getChildAt(selected).performClick();
    }

    @Override public boolean onTouchEvent(MotionEvent event) {
        if(slot<=0)return false;
        float x=Math.max(0,Math.min(2*slot,event.getX()-items.getLeft()-slot/2));
        switch(event.getActionMasked()) {
            case MotionEvent.ACTION_MOVE -> thumb.setTranslationX(x);
            case MotionEvent.ACTION_UP,MotionEvent.ACTION_CANCEL -> {
                int index=visual(Math.round(x/slot));
                if(!sliding && index==selected && event.getActionMasked()==MotionEvent.ACTION_UP)return performClick();
                sliding=false;
                select(event.getActionMasked()==MotionEvent.ACTION_CANCEL?selected:index);
            }
        }
        return true;
    }
}
