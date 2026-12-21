package com.trillplayer.tv

import android.app.Application
import android.content.pm.PackageManager

class TrillApplication : Application() {
    override fun onCreate() {
        super.onCreate()
        if (packageManager.hasSystemFeature(PackageManager.FEATURE_LEANBACK) && getProcessName() == packageName) initCast(this)
    }
}
