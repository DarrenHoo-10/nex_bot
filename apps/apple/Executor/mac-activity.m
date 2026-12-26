// In-process macOS native addon for the actual Node device worker/daemon PID (S1.13 / Stage 2):
// - NSProcessInfo anti-App Nap & keep-awake activity assertions covering the Node worker PID itself,
// - Direct in-process TCC self-check (AXIsProcessTrusted + CGPreflightScreenCaptureAccess, §4.2),
// - Unix domain socket peer verification (LOCAL_PEERPID + getpeereid + proc_pidpath + SecCodeCopyGuestWithAttributes, R11).
//
// Compiled by `scripts/build-mac-executor.mjs` against the pinned Node tarball's N-API headers
// and signed with plain hardened runtime (NO JIT entitlements).
//
// Exports:
//   beginActivity(mode: "anti_app_nap" | "keep_awake", reason: string) -> { handleId: number, pid: number }
//   endActivity(handleId: number) -> boolean
//   activeCount() -> { count: number, pid: number }
//   checkTccPermissions() -> { accessibility: boolean, screenRecording: boolean, pid: number }
//   inspectUnixPeer(fd: number) -> { pid, uid, gid, executablePath, bundleId, teamId, signed } | null

#import <Foundation/Foundation.h>
#import <ApplicationServices/ApplicationServices.h>
#import <CoreGraphics/CoreGraphics.h>
#import <Security/Security.h>
#import <node_api.h>
#include <libproc.h>
#include <string.h>
#include <sys/socket.h>
#include <sys/un.h>
#include <unistd.h>

static NSMutableDictionary<NSNumber *, id<NSObject>> *g_activities = nil;
static uint64_t g_nextHandleId = 1;

static void ensureRegistry(void) {
  if (!g_activities) {
    g_activities = [[NSMutableDictionary alloc] init];
  }
}

static napi_value BeginActivity(napi_env env, napi_callback_info info) {
  size_t argc = 2;
  napi_value argv[2];
  if (napi_get_cb_info(env, info, &argc, argv, NULL, NULL) != napi_ok || argc < 2) {
    napi_throw_type_error(env, NULL, "beginActivity(mode, reason) requires 2 string arguments");
    return NULL;
  }

  char modeBuf[64];
  size_t modeLen = 0;
  if (napi_get_value_string_utf8(env, argv[0], modeBuf, sizeof(modeBuf), &modeLen) != napi_ok) {
    napi_throw_type_error(env, NULL, "mode must be a string");
    return NULL;
  }

  char reasonBuf[256];
  size_t reasonLen = 0;
  if (napi_get_value_string_utf8(env, argv[1], reasonBuf, sizeof(reasonBuf), &reasonLen) != napi_ok) {
    napi_throw_type_error(env, NULL, "reason must be a string");
    return NULL;
  }

  NSActivityOptions options;
  if (strcmp(modeBuf, "keep_awake") == 0) {
    // Prevents App Nap AND idle system sleep while still allowing display sleep.
    options = NSActivityUserInitiated | NSActivityIdleSystemSleepDisabled |
              NSActivitySuddenTerminationDisabled | NSActivityAutomaticTerminationDisabled;
  } else if (strcmp(modeBuf, "anti_app_nap") == 0) {
    // Prevents App Nap throttling inside the actual Node worker without blocking idle system sleep on DC idle.
    options = NSActivityUserInitiatedAllowingIdleSystemSleep |
              NSActivitySuddenTerminationDisabled | NSActivityAutomaticTerminationDisabled;
  } else {
    napi_throw_type_error(env, NULL, "mode must be 'anti_app_nap' or 'keep_awake'");
    return NULL;
  }

  @autoreleasepool {
    ensureRegistry();
    NSString *nsReason = [NSString stringWithUTF8String:reasonBuf];
    if (!nsReason || [nsReason length] == 0) {
      nsReason = @"NexBot Node worker activity";
    }
    id<NSObject> token = [[NSProcessInfo processInfo] beginActivityWithOptions:options reason:nsReason];
    if (!token) {
      napi_throw_error(env, NULL, "NSProcessInfo beginActivityWithOptions returned nil");
      return NULL;
    }
    uint64_t handleId = g_nextHandleId++;
    g_activities[@(handleId)] = token;

    napi_value result;
    napi_create_object(env, &result);
    napi_value vHandle;
    napi_create_double(env, (double)handleId, &vHandle);
    napi_value vPid;
    napi_create_int32(env, (int32_t)getpid(), &vPid);
    napi_set_named_property(env, result, "handleId", vHandle);
    napi_set_named_property(env, result, "pid", vPid);
    return result;
  }
}

static napi_value EndActivity(napi_env env, napi_callback_info info) {
  size_t argc = 1;
  napi_value argv[1];
  if (napi_get_cb_info(env, info, &argc, argv, NULL, NULL) != napi_ok || argc < 1) {
    napi_throw_type_error(env, NULL, "endActivity(handleId) requires 1 number argument");
    return NULL;
  }

  double rawHandle = 0;
  if (napi_get_value_double(env, argv[0], &rawHandle) != napi_ok || rawHandle <= 0) {
    napi_value vFalse;
    napi_get_boolean(env, false, &vFalse);
    return vFalse;
  }

  @autoreleasepool {
    ensureRegistry();
    NSNumber *key = @((uint64_t)rawHandle);
    id<NSObject> token = g_activities[key];
    bool ended = false;
    if (token) {
      [[NSProcessInfo processInfo] endActivity:token];
      [g_activities removeObjectForKey:key];
      ended = true;
    }
    napi_value vResult;
    napi_get_boolean(env, ended, &vResult);
    return vResult;
  }
}

static napi_value ActiveCount(napi_env env, napi_callback_info info) {
  (void)info;
  @autoreleasepool {
    ensureRegistry();
    napi_value result;
    napi_create_object(env, &result);
    napi_value vCount;
    napi_create_int32(env, (int32_t)[g_activities count], &vCount);
    napi_value vPid;
    napi_create_int32(env, (int32_t)getpid(), &vPid);
    napi_set_named_property(env, result, "count", vCount);
    napi_set_named_property(env, result, "pid", vPid);
    return result;
  }
}

/// Checks real macOS Accessibility & Screen Recording TCC grants inside THIS executor process (§4.2).
/// Never infers permission from AssociatedBundleIdentifiers or CUA_DRIVER_HOST_BUNDLE_ID.
static napi_value CheckTccPermissions(napi_env env, napi_callback_info info) {
  (void)info;
  @autoreleasepool {
    bool accessibility = AXIsProcessTrusted() ? true : false;
    bool screenRecording = CGPreflightScreenCaptureAccess() ? true : false;

    napi_value result;
    napi_create_object(env, &result);
    napi_value vAx, vSr, vPid;
    napi_get_boolean(env, accessibility, &vAx);
    napi_get_boolean(env, screenRecording, &vSr);
    napi_create_int32(env, (int32_t)getpid(), &vPid);
    napi_set_named_property(env, result, "accessibility", vAx);
    napi_set_named_property(env, result, "screenRecording", vSr);
    napi_set_named_property(env, result, "pid", vPid);
    return result;
  }
}

/// Inspects a connected Unix domain socket peer using LOCAL_PEERPID + getpeereid + proc_pidpath +
/// SecCodeCopyGuestWithAttributes / SecCodeCopySigningInformation (R11).
static napi_value InspectUnixPeer(napi_env env, napi_callback_info info) {
  size_t argc = 1;
  napi_value argv[1];
  if (napi_get_cb_info(env, info, &argc, argv, NULL, NULL) != napi_ok || argc < 1) {
    napi_throw_type_error(env, NULL, "inspectUnixPeer(fd) requires 1 integer fd argument");
    return NULL;
  }
  int32_t fd = -1;
  if (napi_get_value_int32(env, argv[0], &fd) != napi_ok || fd < 0) {
    napi_value vNull;
    napi_get_null(env, &vNull);
    return vNull;
  }

  pid_t peerPid = 0;
  socklen_t pidLen = sizeof(peerPid);
  if (getsockopt(fd, SOL_LOCAL, LOCAL_PEERPID, &peerPid, &pidLen) != 0 || peerPid <= 1) {
    napi_value vNull;
    napi_get_null(env, &vNull);
    return vNull;
  }

  uid_t peerUid = (uid_t)-1;
  gid_t peerGid = (gid_t)-1;
  if (getpeereid(fd, &peerUid, &peerGid) != 0) {
    napi_value vNull;
    napi_get_null(env, &vNull);
    return vNull;
  }

  @autoreleasepool {
    char pathBuf[PROC_PIDPATHINFO_MAXSIZE];
    memset(pathBuf, 0, sizeof(pathBuf));
    int pathLen = proc_pidpath(peerPid, pathBuf, sizeof(pathBuf));

    NSString *bundleId = nil;
    NSString *teamId = nil;
    bool signedOk = false;

    NSDictionary *attrs = @{ (__bridge id)kSecGuestAttributePid: @(peerPid) };
    SecCodeRef guest = NULL;
    if (SecCodeCopyGuestWithAttributes(NULL, (__bridge CFDictionaryRef)attrs, kSecCSDefaultFlags, &guest) == errSecSuccess && guest != NULL) {
      OSStatus validity = SecCodeCheckValidity(guest, kSecCSDefaultFlags, NULL);
      if (validity == errSecSuccess) {
        signedOk = true;
      }
      SecStaticCodeRef staticCode = NULL;
      if (SecCodeCopyStaticCode(guest, kSecCSDefaultFlags, &staticCode) == errSecSuccess && staticCode != NULL) {
        CFDictionaryRef signInfo = NULL;
        if (SecCodeCopySigningInformation(staticCode, kSecCSSigningInformation, &signInfo) == errSecSuccess && signInfo != NULL) {
          NSDictionary *dict = (__bridge NSDictionary *)signInfo;
          id rawId = dict[(__bridge id)kSecCodeInfoIdentifier];
          if ([rawId isKindOfClass:[NSString class]] && [(NSString *)rawId length] > 0) {
            bundleId = (NSString *)rawId;
          }
          id rawTeam = dict[(__bridge id)kSecCodeInfoTeamIdentifier];
          if ([rawTeam isKindOfClass:[NSString class]] && [(NSString *)rawTeam length] > 0) {
            teamId = (NSString *)rawTeam;
          }
          CFRelease(signInfo);
        }
        CFRelease(staticCode);
      }
      CFRelease(guest);
    }

    napi_value result;
    napi_create_object(env, &result);

    napi_value vPid, vUid, vGid, vSigned;
    napi_create_int32(env, (int32_t)peerPid, &vPid);
    napi_create_uint32(env, (uint32_t)peerUid, &vUid);
    napi_create_uint32(env, (uint32_t)peerGid, &vGid);
    napi_get_boolean(env, signedOk, &vSigned);
    napi_set_named_property(env, result, "pid", vPid);
    napi_set_named_property(env, result, "uid", vUid);
    napi_set_named_property(env, result, "gid", vGid);
    napi_set_named_property(env, result, "signed", vSigned);

    if (pathLen > 0) {
      napi_value vPath;
      napi_create_string_utf8(env, pathBuf, (size_t)pathLen, &vPath);
      napi_set_named_property(env, result, "executablePath", vPath);
    } else {
      napi_value vNull;
      napi_get_null(env, &vNull);
      napi_set_named_property(env, result, "executablePath", vNull);
    }

    if (bundleId) {
      const char *cBundle = [bundleId UTF8String];
      napi_value vBundle;
      napi_create_string_utf8(env, cBundle, NAPI_AUTO_LENGTH, &vBundle);
      napi_set_named_property(env, result, "bundleId", vBundle);
    } else {
      napi_value vNull;
      napi_get_null(env, &vNull);
      napi_set_named_property(env, result, "bundleId", vNull);
    }

    if (teamId) {
      const char *cTeam = [teamId UTF8String];
      napi_value vTeam;
      napi_create_string_utf8(env, cTeam, NAPI_AUTO_LENGTH, &vTeam);
      napi_set_named_property(env, result, "teamId", vTeam);
    } else {
      napi_value vNull;
      napi_get_null(env, &vNull);
      napi_set_named_property(env, result, "teamId", vNull);
    }

    return result;
  }
}

static void CleanupActivities(void *arg) {
  (void)arg;
  @autoreleasepool {
    if (!g_activities) return;
    for (id<NSObject> token in [g_activities allValues]) {
      [[NSProcessInfo processInfo] endActivity:token];
    }
    [g_activities removeAllObjects];
  }
}

static napi_value Init(napi_env env, napi_value exports) {
  napi_value fnBegin;
  napi_create_function(env, "beginActivity", NAPI_AUTO_LENGTH, BeginActivity, NULL, &fnBegin);
  napi_set_named_property(env, exports, "beginActivity", fnBegin);

  napi_value fnEnd;
  napi_create_function(env, "endActivity", NAPI_AUTO_LENGTH, EndActivity, NULL, &fnEnd);
  napi_set_named_property(env, exports, "endActivity", fnEnd);

  napi_value fnCount;
  napi_create_function(env, "activeCount", NAPI_AUTO_LENGTH, ActiveCount, NULL, &fnCount);
  napi_set_named_property(env, exports, "activeCount", fnCount);

  napi_value fnTcc;
  napi_create_function(env, "checkTccPermissions", NAPI_AUTO_LENGTH, CheckTccPermissions, NULL, &fnTcc);
  napi_set_named_property(env, exports, "checkTccPermissions", fnTcc);

  napi_value fnPeer;
  napi_create_function(env, "inspectUnixPeer", NAPI_AUTO_LENGTH, InspectUnixPeer, NULL, &fnPeer);
  napi_set_named_property(env, exports, "inspectUnixPeer", fnPeer);

  napi_add_env_cleanup_hook(env, CleanupActivities, NULL);
  return exports;
}

NAPI_MODULE(mac_activity, Init)
