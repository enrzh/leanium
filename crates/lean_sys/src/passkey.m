// Browser process only. All entry points and controller state are main-thread confined.
#import <AuthenticationServices/AuthenticationServices.h>
#import <Security/SecTask.h>
#import <Security/CodeSigning.h>
#import <AppKit/AppKit.h>

static BOOL entitled(void) {
    SecTaskRef task = SecTaskCreateFromSelf(NULL);
    if (!task) return NO;
    CFTypeRef value = SecTaskCopyValueForEntitlement(task,
        CFSTR("com.apple.developer.web-browser.public-key-credential"), NULL);
    CFRelease(task);
    if (!value) return NO;
    BOOL allowed = value == kCFBooleanTrue;
    CFRelease(value);
    if (!allowed) return NO;

    SecCodeRef code = NULL;
    if (SecCodeCopySelf(kSecCSDefaultFlags, &code) != errSecSuccess) return NO;
    CFDictionaryRef raw = NULL;
    OSStatus status = SecCodeCopySigningInformation((SecStaticCodeRef)code,
        kSecCSSigningInformation | kSecCSDynamicInformation, &raw);
    CFRelease(code);
    if (status != errSecSuccess) return NO;
    NSDictionary *info = CFBridgingRelease(raw);
    NSNumber *flags = info[(__bridge NSString *)kSecCodeInfoFlags];
    NSNumber *live = info[(__bridge NSString *)kSecCodeInfoStatus];
    NSString *team = info[(__bridge NSString *)kSecCodeInfoTeamIdentifier];
    return flags && !(flags.unsignedIntValue & kSecCodeSignatureAdhoc) &&
        (live.unsignedIntValue & kSecCodeStatusValid) && team.length > 0;
}

#define Manager ASAuthorizationWebBrowserPublicKeyCredentialManager

// 0 unavailable, 1 can ask, 2 authorized, 3 also confirmed configured.
int lean_passkey_state(void) {
    if (@available(macOS 13.5, *)) {
        if (!entitled()) return 0;
        switch ([Manager new].authorizationStateForPlatformCredentials) {
            case ASAuthorizationWebBrowserPublicKeyCredentialManagerAuthorizationStateNotDetermined:
                return 1;
            case ASAuthorizationWebBrowserPublicKeyCredentialManagerAuthorizationStateAuthorized:
#if __MAC_OS_X_VERSION_MAX_ALLOWED >= 260200
                if (@available(macOS 26.2, *)) {
                    if ([Manager isDeviceConfiguredForPasskeys]) return 3;
                }
#endif
                return 2;
            default: return 0;
        }
    }
    return 0;
}

typedef struct { const void *ptr; size_t len; } Bytes;
static NSData *data(Bytes b) { return [NSData dataWithBytes:b.ptr length:b.len]; }
static NSString *text(Bytes b) {
    return [[NSString alloc] initWithBytes:b.ptr length:b.len encoding:NSUTF8StringEncoding];
}

API_AVAILABLE(macos(13.5))
@interface LeanPasskey : NSObject <ASAuthorizationControllerDelegate, ASAuthorizationControllerPresentationContextProviding>
@property(nonatomic,strong) NSWindow *parent;
@property(nonatomic,strong) Manager *manager;
@property(nonatomic,strong) ASAuthorizationController *controller;
@property(nonatomic,strong) NSArray<NSData *> *fields;
@property(nonatomic) BOOL create;
@property(nonatomic) int state;
@end

@implementation LeanPasskey
- (ASPresentationAnchor)presentationAnchorForAuthorizationController:(ASAuthorizationController *)controller {
    return self.parent;
}
- (void)authorizationController:(ASAuthorizationController *)controller didCompleteWithError:(NSError *)error {
    self.state = -1;
}
- (void)authorizationController:(ASAuthorizationController *)controller didCompleteWithAuthorization:(ASAuthorization *)authorization {
    id credential = authorization.credential;
    ASAuthorizationPublicKeyCredentialAttachment attachment;
    self.state = -1;
    if (self.create && [credential isKindOfClass:ASAuthorizationPlatformPublicKeyCredentialRegistration.class]) {
        ASAuthorizationPlatformPublicKeyCredentialRegistration *r = credential;
        if (!r.rawAttestationObject || !r.rawClientDataJSON || !r.credentialID) return;
        self.fields = @[r.rawClientDataJSON, r.credentialID, r.rawAttestationObject];
        attachment = r.attachment;
    } else if (!self.create && [credential isKindOfClass:ASAuthorizationPlatformPublicKeyCredentialAssertion.class]) {
        ASAuthorizationPlatformPublicKeyCredentialAssertion *r = credential;
        if (!r.rawClientDataJSON || !r.credentialID || !r.rawAuthenticatorData || !r.signature) return;
        self.fields = @[r.rawClientDataJSON, r.credentialID, r.rawAuthenticatorData, r.signature, r.userID ?: NSData.data];
        attachment = r.attachment;
    } else return;
    if (attachment == ASAuthorizationPublicKeyCredentialAttachmentPlatform) self.state = 2;
    if (attachment == ASAuthorizationPublicKeyCredentialAttachmentCrossPlatform) self.state = 3;
}
@end

// Authorization completion only signals readiness. Rust checks the live job again
// before presenting the actual request. No late callback can launch another UI.
void *lean_passkey_new(void *view) {
    if (@available(macOS 13.5, *)) {
        int state = lean_passkey_state();
        NSWindow *parent = [(__bridge NSView *)view window];
        if (!state || !parent.isKeyWindow || parent.attachedSheet) return NULL;
        LeanPasskey *job = [LeanPasskey new];
        job.parent = parent;
        if (state == 1) {
            job.manager = [Manager new];
            __weak LeanPasskey *weakJob = job;
            [job.manager requestAuthorizationForPublicKeyCredentials:^(ASAuthorizationWebBrowserPublicKeyCredentialManagerAuthorizationState result) {
                dispatch_async(dispatch_get_main_queue(), ^{
                    weakJob.state = result == ASAuthorizationWebBrowserPublicKeyCredentialManagerAuthorizationStateAuthorized ? 1 : -1;
                });
            }];
        } else job.state = 1;
        return (__bridge_retained void *)job;
    }
    return NULL;
}

API_AVAILABLE(macos(13.5))
void lean_passkey_start(void *handle, Bytes origin, Bytes rp, Bytes challenge, Bytes name,
                        Bytes display, Bytes user, const Bytes *ids, size_t count, int uv, int hybrid) {
    LeanPasskey *job = (__bridge LeanPasskey *)handle;
    job.state = -1;
    if (!job.parent.isKeyWindow || job.parent.attachedSheet || lean_passkey_state() < 2) return;
    ASPublicKeyCredentialClientData *client = [[ASPublicKeyCredentialClientData alloc]
        initWithChallenge:data(challenge) origin:text(origin)];
    client.crossOrigin = ASPublicKeyCredentialClientDataCrossOriginValueSameOriginWithAncestors;
    ASAuthorizationPlatformPublicKeyCredentialProvider *provider =
        [[ASAuthorizationPlatformPublicKeyCredentialProvider alloc] initWithRelyingPartyIdentifier:text(rp)];
    NSMutableArray *list = [NSMutableArray array];
    for (size_t i = 0; i < count; ++i) {
        [list addObject:[[ASAuthorizationPlatformPublicKeyCredentialDescriptor alloc] initWithCredentialID:data(ids[i])]];
    }
    ASAuthorizationPublicKeyCredentialUserVerificationPreference preference =
        uv == 1 ? ASAuthorizationPublicKeyCredentialUserVerificationPreferenceRequired :
        uv == 2 ? ASAuthorizationPublicKeyCredentialUserVerificationPreferenceDiscouraged :
        ASAuthorizationPublicKeyCredentialUserVerificationPreferencePreferred;
    ASAuthorizationRequest *request;
    job.create = user.len != 0;
    if (job.create) {
        ASAuthorizationPlatformPublicKeyCredentialRegistrationRequest *r =
            [provider createCredentialRegistrationRequestWithClientData:client name:text(name) userID:data(user)];
        r.displayName = text(display);
        r.excludedCredentials = list;
        r.shouldShowHybridTransport = hybrid;
        r.userVerificationPreference = preference;
        r.attestationPreference = ASAuthorizationPublicKeyCredentialAttestationKindNone;
        request = r;
    } else {
        ASAuthorizationPlatformPublicKeyCredentialAssertionRequest *r =
            [provider createCredentialAssertionRequestWithClientData:client];
        r.allowedCredentials = list;
        r.shouldShowHybridTransport = hybrid;
        r.userVerificationPreference = preference;
        request = r;
    }
    if (!request) return;
    job.controller = [[ASAuthorizationController alloc] initWithAuthorizationRequests:@[request]];
    job.controller.delegate = job;
    job.controller.presentationContextProvider = job;
    job.state = 0;
    [job.controller performRequests];
}

API_AVAILABLE(macos(13.5))
int lean_passkey_poll(void *handle) { return [(__bridge LeanPasskey *)handle state]; }

API_AVAILABLE(macos(13.5))
Bytes lean_passkey_field(void *handle, size_t i) {
    NSArray *fields = [(__bridge LeanPasskey *)handle fields];
    NSData *item = i < fields.count ? fields[i] : nil;
    return (Bytes){item.bytes, item.length};
}

API_AVAILABLE(macos(13.5))
void lean_passkey_drop(void *handle) {
    LeanPasskey *job = CFBridgingRelease(handle);
    job.controller.delegate = nil;
    job.controller.presentationContextProvider = nil;
    if (!job.state) [job.controller cancel];
}
