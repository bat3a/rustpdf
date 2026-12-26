package dev.rustpdf;

import org.json.*;
import java.io.*;
import java.net.*;
import java.util.regex.*;

final class ReleaseCheck {
    private static final String REPO="badgujarkunal93-blip/rustpdf";
    private static final Pattern APK=Pattern.compile("RustPDF-([0-9]{1,6}[.][0-9]{1,6}[.][0-9]{1,6})-universal[.]apk");
    record Update(String version,String url) {}

    static boolean newer(String candidate,String installed) {
        String[] a=candidate.split("[.]"), b=installed.split("[.]");
        for(int i=0;i<3;i++) {
            int cmp=Integer.compare(Integer.parseInt(a[i]),Integer.parseInt(b[i]));
            if(cmp!=0)return cmp>0;
        }
        return false;
    }

    static Update find(JSONArray releases,String installed) throws JSONException {
        Update best=null;
        for(int i=0;i<releases.length();i++) {
            JSONObject release=releases.getJSONObject(i);
            if(release.optBoolean("draft") || release.optBoolean("prerelease"))continue;
            String tag=release.optString("tag_name");
            JSONArray assets=release.optJSONArray("assets");
            if(assets==null)continue;
            for(int j=0;j<assets.length();j++) {
                JSONObject asset=assets.getJSONObject(j);
                Matcher match=APK.matcher(asset.optString("name"));
                if(!match.matches() || !"uploaded".equals(asset.optString("state")))continue;
                String version=match.group(1);
                if(!tag.equals("android-v"+version) && !tag.equals("v"+version))continue;
                if(!newer(version,best==null?installed:best.version()))continue;
                String url="https://github.com/"+REPO+"/releases/download/"+tag+"/"+match.group();
                if(url.equals(asset.optString("browser_download_url")))best=new Update(version,url);
            }
        }
        return best;
    }

    static Update latest(String installed) throws IOException,JSONException {
        HttpURLConnection connection=(HttpURLConnection)new URL(
                "https://api.github.com/repos/"+REPO+"/releases?per_page=30").openConnection();
        try {
            connection.setInstanceFollowRedirects(false);
            connection.setConnectTimeout(4500);
            connection.setReadTimeout(6000);
            connection.setRequestProperty("User-Agent","RustPDF-Android");
            if(connection.getResponseCode()!=200)throw new IOException();
            try(InputStream input=connection.getInputStream();
                ByteArrayOutputStream data=new ByteArrayOutputStream()) {
                byte[] buffer=new byte[8192];
                for(int n;(n=input.read(buffer))!=-1;) {
                    if(data.size()+n>2097152)throw new IOException();
                    data.write(buffer,0,n);
                }
                return find(new JSONArray(data.toString("UTF-8")),installed);
            }
        } finally {connection.disconnect();}
    }
}
