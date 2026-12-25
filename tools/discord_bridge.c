// Built privately against the operator's Discord Social SDK. All calls are
// serialized by the Android main looper. This library has no game dependencies.
#include <jni.h>
#include <cdiscord.h>
#include <stdatomic.h>
#include <inttypes.h>
#include <stdio.h>
#include <string.h>

#define RPC(name) Java_org_guitargirlresuscitation_memorial_DiscordPresence_##name
static Discord_Client client;
static bool active;
static atomic_int status;
static atomic_int error_code;
static uint64_t application_id;

// Called only from JNI entry points on the Android main thread, not from
// Discord callbacks. No account, session, track or save data is logged.
static void journal(JNIEnv *env, const char *message) {
    jclass log = (*env)->FindClass(env, "org/guitargirlresuscitation/memorial/RuntimeJournal");
    if (!log) { (*env)->ExceptionClear(env); return; }
    jmethodID event = (*env)->GetStaticMethodID(env, log, "event", "(Ljava/lang/String;)V");
    if (!event) { (*env)->ExceptionClear(env); return; }
    jstring line = (*env)->NewStringUTF(env, message);
    if (line) (*env)->CallStaticVoidMethod(env, log, event, line);
    if ((*env)->ExceptionCheck(env)) (*env)->ExceptionClear(env);
}

// Keep existing key-based deployments compatible. A cdn_<asset ID> marker
// selects the registered asset directly without a mobile key lookup.
static void set_identity(Discord_Activity *activity, uint64_t id, uint8_t *key, size_t size) {
    static uint8_t title[] = "Guitar Girl Fan Memorial Build";
    Discord_Activity_SetName(activity, (Discord_String){title, sizeof(title) - 1});
    if (!size) return;
    char url[128];
    Discord_String image = {key, size};
    if (size >= 21 && size <= 24 && !memcmp(key, "cdn_", 4)) {
        for (size_t i = 4; i < size; ++i) if (key[i] < '0' || key[i] > '9') return;
        int n = snprintf(url, sizeof(url), "https://cdn.discordapp.com/app-assets/%" PRIu64 "/%.*s.png",
                         id, (int)size - 4, (char *)key + 4);
        if (n < 1 || n >= (int)sizeof(url)) return;
        image = (Discord_String){(uint8_t *)url, (size_t)n};
    }
    Discord_ActivityAssets assets;
    Discord_ActivityAssets_Init(&assets);
    Discord_ActivityAssets_SetLargeImage(&assets, &image);
    Discord_Activity_SetAssets(activity, &assets);
    Discord_ActivityAssets_Drop(&assets);
}

static void published(Discord_ClientResult *result, void *unused) {
    (void)unused;
    atomic_store(&error_code, Discord_ClientResult_ErrorCode(result));
    atomic_store(&status, Discord_ClientResult_Successful(result) ? 1 : -1);
}

JNIEXPORT void JNICALL RPC(start)(JNIEnv *env, jclass type, jlong app) {
    if (active) return;
    Discord_Client_Init(&client);
    Discord_Client_SetApplicationId(&client, (uint64_t)app);
    application_id = Discord_Client_GetApplicationId(&client);
    char line[160];
    snprintf(line, sizeof(line), "Discord RPC v2: requested=%" PRIu64 " sdk=%" PRIu64,
             (uint64_t)app, application_id);
    journal(env, line);
    if (!application_id || application_id != (uint64_t)app) {
        Discord_Client_Drop(&client);
        journal(env, "Discord RPC disabled: application ID mismatch");
        return;
    }
    active = true;
    atomic_store(&status, 0);
}

JNIEXPORT jint JNICALL RPC(pump)(JNIEnv *env, jclass type) {
    if (active) Discord_RunCallbacks();
    int result = atomic_exchange(&status, 0);
    if (result) {
        char line[96];
        snprintf(line, sizeof(line), "Discord RPC update=%s error_code=%d",
                 result > 0 ? "ok" : "failed", atomic_load(&error_code));
        journal(env, line);
    }
    return result;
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
        jbyte buffer[128];
        if (size > 128) size = 0;
        if (size) (*env)->GetByteArrayRegion(env, logo, 0, size, buffer);
        set_identity(&activity, application_id, (uint8_t *)buffer, (size_t)size);
        journal(env, size >= 21 && !memcmp(buffer, "cdn_", 4)
                     ? "Discord RPC sending: explicit name, CDN image"
                     : "Discord RPC sending: explicit name, standard image");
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
