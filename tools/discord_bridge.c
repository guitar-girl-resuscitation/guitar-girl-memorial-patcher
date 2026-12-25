// Built privately against the operator's Discord Social SDK. All calls are
// serialized by the Android main looper. This library has no game dependencies.
#include <jni.h>
#include <cdiscord.h>
#include <stdatomic.h>

#define RPC(name) Java_org_guitargirlresuscitation_memorial_DiscordPresence_##name
static Discord_Client client;
static bool active;
static atomic_int status;

static void published(Discord_ClientResult *result, void *unused) {
    (void)unused;
    atomic_store(&status, Discord_ClientResult_Successful(result) ? 1 : -1);
}

JNIEXPORT void JNICALL RPC(start)(JNIEnv *env, jclass type, jlong app) {
    if (active) return;
    Discord_Client_Init(&client);
    Discord_Client_SetApplicationId(&client, (uint64_t)app);
    active = true;
    atomic_store(&status, 0);
}

JNIEXPORT jint JNICALL RPC(pump)(JNIEnv *env, jclass type) {
    if (active) Discord_RunCallbacks();
    return atomic_exchange(&status, 0);
}

JNIEXPORT void JNICALL RPC(stop)(JNIEnv *env, jclass type) {
    if (!active) return;
    Discord_Client_ClearRichPresence(&client);
    Discord_RunCallbacks();
    Discord_Client_Drop(&client);
    active = false;
}

JNIEXPORT void JNICALL RPC(update)(JNIEnv *env, jclass type, jbyteArray details,
                                   jbyteArray state, jlong since, jbyteArray logo) {
    if (!active) return;
    jbyte *a = (*env)->GetByteArrayElements(env, details, NULL);
    if (!a) return;
    jbyte *b = (*env)->GetByteArrayElements(env, state, NULL);
    if (b) {
        Discord_String line1 = {(uint8_t*)a, (*env)->GetArrayLength(env, details)};
        Discord_String line2 = {(uint8_t*)b, (*env)->GetArrayLength(env, state)};
        Discord_Activity activity;
        Discord_Activity_Init(&activity);
        Discord_Activity_SetType(&activity, Discord_ActivityTypes_Playing);
        Discord_Activity_SetDetails(&activity, &line1);
        Discord_Activity_SetState(&activity, &line2);
        jsize size = (*env)->GetArrayLength(env, logo);
        if (size > 0 && size <= 128) {
            jbyte buffer[128];
            (*env)->GetByteArrayRegion(env, logo, 0, size, buffer);
            Discord_String key = {(uint8_t*)buffer, size};
            Discord_ActivityAssets assets;
            Discord_ActivityAssets_Init(&assets);
            Discord_ActivityAssets_SetLargeImage(&assets, &key);
            Discord_Activity_SetAssets(&activity, &assets);
            Discord_ActivityAssets_Drop(&assets);
        }
        Discord_ActivityTimestamps time;
        Discord_ActivityTimestamps_Init(&time);
        Discord_ActivityTimestamps_SetStart(&time, (uint64_t)since);
        Discord_Activity_SetTimestamps(&activity, &time);
        Discord_Client_UpdateRichPresence(&client, &activity, published, NULL, NULL);
        Discord_ActivityTimestamps_Drop(&time);
        Discord_Activity_Drop(&activity);
        (*env)->ReleaseByteArrayElements(env, state, b, JNI_ABORT);
    }
    (*env)->ReleaseByteArrayElements(env, details, a, JNI_ABORT);
}
