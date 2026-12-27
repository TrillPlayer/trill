#include <jni.h>

extern void trill_rust_prepare(void);
extern void trill_rust_stop(void);
extern void trill_rust_route(const char *host);
extern int trill_rust_device_id(void);
extern int trill_rust_wait_change(int seen);
extern int trill_rust_play(const char *host, const char *mac, const char *name);
extern void trill_rust_tap(_Bool on);
extern void trill_rust_host_volume(_Bool on);
extern int trill_rust_tap_read(float *out, int max_frames);
extern void trill_rust_local_files(const char *list);

JNIEXPORT void JNICALL Java_com_trillplayer_android_RustLibrary_prepare(JNIEnv *env, jobject library) {
    (void)env;
    (void)library;
    trill_rust_prepare();
}

JNIEXPORT void JNICALL Java_com_trillplayer_android_RustLibrary_stop(JNIEnv *env, jobject library) {
    (void)env;
    (void)library;
    trill_rust_stop();
}

JNIEXPORT void JNICALL Java_com_trillplayer_android_RustLibrary_updateRoute(
    JNIEnv *env, jobject library, jstring host
) {
    (void)library;
    if (host == NULL) {
        trill_rust_route(NULL);
        return;
    }
    const char *address = (*env)->GetStringUTFChars(env, host, NULL);
    if (address == NULL) {
        return;
    }
    trill_rust_route(address);
    (*env)->ReleaseStringUTFChars(env, host, address);
}

JNIEXPORT jint JNICALL Java_com_trillplayer_android_RustLibrary_deviceId(JNIEnv *env, jobject library) {
    (void)env;
    (void)library;
    return trill_rust_device_id();
}

JNIEXPORT jint JNICALL Java_com_trillplayer_android_RustLibrary_waitChange(JNIEnv *env, jobject library, jint seen) {
    (void)env;
    (void)library;
    return trill_rust_wait_change(seen);
}

JNIEXPORT jint JNICALL Java_com_trillplayer_android_RustLibrary_run(
    JNIEnv *env, jobject library, jstring host, jstring mac, jbyteArray name
) {
    (void)library;
    char display_name[64];
    jsize length = (*env)->GetArrayLength(env, name);
    if (length < 1 || length >= (jsize)sizeof(display_name)) {
        return 1;
    }
    (*env)->GetByteArrayRegion(env, name, 0, length, (jbyte *)display_name);
    if ((*env)->ExceptionCheck(env)) {
        return 1;
    }
    display_name[length] = '\0';
    const char *address = (*env)->GetStringUTFChars(env, host, NULL);
    if (address == NULL) {
        return 1;
    }
    const char *player = (*env)->GetStringUTFChars(env, mac, NULL);
    if (player == NULL) {
        (*env)->ReleaseStringUTFChars(env, host, address);
        return 1;
    }
    int result = trill_rust_play(address, player, display_name);
    (*env)->ReleaseStringUTFChars(env, mac, player);
    (*env)->ReleaseStringUTFChars(env, host, address);
    return result;
}

JNIEXPORT void JNICALL Java_com_trillplayer_android_RustLibrary_tap(JNIEnv *env, jobject library, jboolean on) {
    (void)env;
    (void)library;
    trill_rust_tap(on == JNI_TRUE);
}

/* Copy recent output (interleaved stereo) into `out`; returns frames copied. */
JNIEXPORT jint JNICALL Java_com_trillplayer_android_RustLibrary_tapRead(
    JNIEnv *env, jobject library, jfloatArray out
) {
    (void)library;
    jsize length = (*env)->GetArrayLength(env, out);
    jfloat *samples = (*env)->GetPrimitiveArrayCritical(env, out, NULL);
    if (samples == NULL) {
        return 0;
    }
    int frames = trill_rust_tap_read(samples, length / 2);
    (*env)->ReleasePrimitiveArrayCritical(env, out, samples, 0);
    return frames;
}

JNIEXPORT void JNICALL Java_com_trillplayer_android_RustLibrary_hostVolume(JNIEnv *env, jobject library, jboolean on) {
    (void)env;
    (void)library;
    trill_rust_host_volume(on == JNI_TRUE);
}

/* The downloads the player may play instead of streaming: one per line, as
   revision, MIME type and path separated by tabs. */
JNIEXPORT void JNICALL Java_com_trillplayer_android_RustLibrary_localFiles(JNIEnv *env, jobject library, jstring list) {
    (void)library;
    if (list == NULL) {
        return;
    }
    const char *files = (*env)->GetStringUTFChars(env, list, NULL);
    if (files == NULL) {
        return;
    }
    trill_rust_local_files(files);
    (*env)->ReleaseStringUTFChars(env, list, files);
}
