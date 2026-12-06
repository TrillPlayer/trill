/* Trill's JNI wrapper around projectM, the MilkDrop engine (LGPL-2.1), which
 * is linked as its own shared library, libprojectM-4.so. Every call here runs
 * on the GLSurfaceView's render thread, with its GLES 3 context current. */

#include <jni.h>
#include <stdbool.h>
#include <stdint.h>
#include <stdlib.h>
#include <projectM-4/projectM.h>

typedef struct {
    projectm_handle engine;
    bool wants_preset;
} Milkdrop;

static void switch_requested(bool hard_cut, void *data) {
    (void)hard_cut;
    ((Milkdrop *)data)->wants_preset = true;
}

JNIEXPORT jlong JNICALL Java_com_trillplayer_tv_Milkdrop_create(
    JNIEnv *env, jclass type, jint width, jint height
) {
    (void)env;
    (void)type;
    Milkdrop *milkdrop = calloc(1, sizeof(Milkdrop));
    if (milkdrop == NULL) {
        return 0;
    }
    milkdrop->engine = projectm_create();
    if (milkdrop->engine == NULL) {
        free(milkdrop);
        return 0;
    }
    projectm_handle engine = milkdrop->engine;
    /* A coarser mesh and 30 fps keep the TV's Mali GPU comfortable. */
    projectm_set_mesh_size(engine, 48, 32);
    projectm_set_fps(engine, 30);
    projectm_set_preset_duration(engine, 30.0);
    projectm_set_soft_cut_duration(engine, 2.5);
    projectm_set_hard_cut_enabled(engine, false);
    /* Halve how far beats swing the levels presets react to (our projectM
     * patch makes this setting work), so fewer presets strobe. */
    projectm_set_beat_sensitivity(engine, 0.5f);
    projectm_set_aspect_correction(engine, true);
    projectm_set_window_size(engine, (size_t)width, (size_t)height);
    projectm_set_preset_switch_requested_event_callback(engine, switch_requested, milkdrop);
    milkdrop->wants_preset = true;
    return (jlong)(intptr_t)milkdrop;
}

JNIEXPORT void JNICALL Java_com_trillplayer_tv_Milkdrop_resize(
    JNIEnv *env, jclass type, jlong handle, jint width, jint height
) {
    (void)env;
    (void)type;
    Milkdrop *milkdrop = (Milkdrop *)(intptr_t)handle;
    if (milkdrop != NULL) {
        projectm_set_window_size(milkdrop->engine, (size_t)width, (size_t)height);
    }
}

JNIEXPORT void JNICALL Java_com_trillplayer_tv_Milkdrop_load(
    JNIEnv *env, jclass type, jlong handle, jstring preset, jboolean smooth
) {
    (void)type;
    Milkdrop *milkdrop = (Milkdrop *)(intptr_t)handle;
    if (milkdrop == NULL || preset == NULL) {
        return;
    }
    const char *data = (*env)->GetStringUTFChars(env, preset, NULL);
    if (data == NULL) {
        return;
    }
    milkdrop->wants_preset = false;
    projectm_load_preset_data(milkdrop->engine, data, smooth == JNI_TRUE);
    (*env)->ReleaseStringUTFChars(env, preset, data);
}

/* Feed `frames` stereo frames from `samples`, draw one frame, and say whether
 * projectM wants the next preset. */
JNIEXPORT jboolean JNICALL Java_com_trillplayer_tv_Milkdrop_render(
    JNIEnv *env, jclass type, jlong handle, jfloatArray samples, jint frames
) {
    (void)type;
    Milkdrop *milkdrop = (Milkdrop *)(intptr_t)handle;
    if (milkdrop == NULL) {
        return JNI_FALSE;
    }
    if (frames > 0) {
        jfloat *pcm = (*env)->GetPrimitiveArrayCritical(env, samples, NULL);
        if (pcm != NULL) {
            projectm_pcm_add_float(milkdrop->engine, pcm, (unsigned int)frames, PROJECTM_STEREO);
            (*env)->ReleasePrimitiveArrayCritical(env, samples, pcm, JNI_ABORT);
        }
    }
    projectm_opengl_render_frame(milkdrop->engine);
    return milkdrop->wants_preset ? JNI_TRUE : JNI_FALSE;
}

JNIEXPORT void JNICALL Java_com_trillplayer_tv_Milkdrop_destroy(JNIEnv *env, jclass type, jlong handle) {
    (void)env;
    (void)type;
    Milkdrop *milkdrop = (Milkdrop *)(intptr_t)handle;
    if (milkdrop != NULL) {
        projectm_destroy(milkdrop->engine);
        free(milkdrop);
    }
}
