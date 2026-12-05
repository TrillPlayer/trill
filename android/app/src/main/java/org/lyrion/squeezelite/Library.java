package org.lyrion.squeezelite;

import android.util.Log;
import androidx.annotation.Keep;

// JNI method names match the pinned Android Squeezelite port.
@Keep
public final class Library {
    static {
        System.loadLibrary("squeezelite");
    }

    public native void start(String server, String mac, String name, int idle, int fixedVolume,
                             int logLevel, int mobileNetwork, int bufferSize, int forceOpenSles);
    public native void stop();

    public void outputChanged(int spdif, int dac) {}
    public void volumeChanged(int left, int right) {}
    public void playbackStateChanged(boolean playing) {}
    public void nativeLog(String message) {
        Log.d("TrillSqueezelite", message);
    }
}
