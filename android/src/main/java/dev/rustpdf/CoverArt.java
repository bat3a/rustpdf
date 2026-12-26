package dev.rustpdf;

import android.content.Context;
import android.graphics.*;
import android.view.View;

/** Render the cover at device resolution without loading a bitmap. */
final class CoverArt extends View {
    private final Paint ink = new Paint(Paint.ANTI_ALIAS_FLAG);
    private final Path path = new Path();

    CoverArt(Context context) {
        super(context);
        setImportantForAccessibility(IMPORTANT_FOR_ACCESSIBILITY_NO);
    }

    private void box(Canvas c, float x, float y, float w, float h, float radius, int color) {
        ink.setColor(color);
        c.drawRoundRect(x,y,x+w,y+h,radius,radius,ink);
    }

    private void spark(Canvas canvas, float x, float y, float r) {
        path.rewind();
        path.moveTo(x,y-r);
        path.quadTo(x,y,x+r,y);
        path.quadTo(x,y,x,y+r);
        path.quadTo(x,y,x-r,y);
        path.quadTo(x,y,x,y-r);
        ink.setColor(0xfff4edff);
        canvas.drawPath(path,ink);
    }

    @Override protected void onDraw(Canvas c) {
        float scale = Math.min(getWidth()/152f,getHeight()/150f);
        c.translate((getWidth()-152*scale)/2,(getHeight()-150*scale)/2);
        c.scale(scale,scale);
        c.save();
        c.rotate(23,85,77);
        box(c,54,27,73,101,10,0x70382792);
        box(c,52,21,73,101,10,0xffada2ff);
        c.restore();
        c.save();
        c.rotate(6,78,80);
        box(c,44,28,73,100,10,0x64422699);
        box(c,43,22,73,100,10,0xffdedaff);
        c.restore();
        c.save();
        c.rotate(-11,73,75);
        box(c,35,27,76,104,10,0x45271984);
        box(c,34,22,76,104,10,0xffcbc5ff);
        path.rewind();
        path.moveTo(44,19);path.lineTo(87,19);path.lineTo(110,42);
        path.lineTo(110,112);path.quadTo(110,123,99,123);
        path.lineTo(45,123);path.quadTo(34,123,34,112);
        path.lineTo(34,30);path.quadTo(34,19,44,19);
        ink.setColor(Color.WHITE);c.drawPath(path,ink);
        path.rewind();path.moveTo(87,19);path.lineTo(87,34);
        path.quadTo(87,42,95,42);path.lineTo(110,42);
        ink.setColor(0xffc3bbff);c.drawPath(path,ink);
        box(c,46,46,26,5,2.5f,0xff8072ea);
        box(c,46,58,51,4,2,0xffdedbfa);
        box(c,46,68,43,4,2,0xffdedbfa);
        box(c,22,83,62,29,7,0xffbf3658);
        box(c,22,80,62,29,7,0xffff5471);
        ink.setColor(Color.WHITE);
        ink.setTextSize(17);
        ink.setTypeface(Typeface.DEFAULT_BOLD);
        c.drawText("PDF",36,101,ink);
        c.restore();
        spark(c,17,27,9); spark(c,129,117,8); spark(c,141,101,4);
    }
}
