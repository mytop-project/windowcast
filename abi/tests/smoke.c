/* Links the installed libonii-windowcast through its C header only, as an app in another language would
 * (mytop-project/tracker#1035, 7.2): a PIN exchange between two identities, a proof checked, a wrong signer
 * refused. Built and run by .github/workflows/abi.yml against the built shared library. */
#include <stdio.h>
#include <string.h>
#include "onii-windowcast.h"

#define CHECK(cond)                                                    \
    do {                                                               \
        if (!(cond)) {                                                 \
            fprintf(stderr, "failed at line %d: %s\n", __LINE__, #cond); \
            return 1;                                                  \
        }                                                              \
    } while (0)

static int message(OniiWcPairing *p, uint8_t *out, size_t cap) {
    int64_t n = onii_wc_pairing_message(p, out, cap);
    return n > 0 && (size_t)n <= cap ? (int)n : -1;
}

int main(void) {
    uint32_t v = onii_wc_version();
    printf("libonii-windowcast %u.%u.%u\n", v >> 16, (v >> 8) & 0xff, v & 0xff);

    OniiWcIdentity *client = onii_wc_identity_generate();
    OniiWcIdentity *host = onii_wc_identity_generate();
    CHECK(client && host);

    char pin[7];
    CHECK(onii_wc_generate_pin(pin) == ONII_WC_OK && strlen(pin) == 6);
    OniiWcPairing *c = onii_wc_pairing_start(ONII_WC_ROLE_CLIENT, pin);
    OniiWcPairing *h = onii_wc_pairing_start(ONII_WC_ROLE_HOST, pin);
    uint8_t cm[256], hm[256];
    int cn = message(c, cm, sizeof cm), hn = message(h, hm, sizeof hm);
    CHECK(cn > 0 && hn > 0);
    OniiWcSessionKey *ck = NULL, *hk = NULL;
    CHECK(onii_wc_pairing_finish(c, hm, (size_t)hn, &ck) == ONII_WC_OK);
    CHECK(onii_wc_pairing_finish(h, cm, (size_t)cn, &hk) == ONII_WC_OK);

    OniiWcHello ch = {0}, hh = {0};
    CHECK(onii_wc_identity_peer_id(client, ch.peer) == ONII_WC_OK);
    CHECK(onii_wc_identity_peer_id(host, hh.peer) == ONII_WC_OK);
    onii_wc_fresh_nonce(ch.nonce);
    onii_wc_fresh_nonce(hh.nonce);
    uint8_t binding[32] = {0};
    const uint8_t label[] = "smoke";
    const uint8_t description[] = "v=0";
    uint8_t transcript[512];
    int64_t tn = onii_wc_transcript(label, sizeof label, 0, &ch, &hh, binding, description,
                                    sizeof description - 1, transcript, sizeof transcript);
    CHECK(tn > 0 && tn <= (int64_t)sizeof transcript);

    uint8_t signature[64], tag[32];
    CHECK(onii_wc_prove(client, ck, transcript, (size_t)tn, signature, tag) == ONII_WC_OK);
    CHECK(onii_wc_check(ch.peer, hk, transcript, (size_t)tn, signature, 64, tag) == ONII_WC_OK);
    CHECK(onii_wc_check(hh.peer, hk, transcript, (size_t)tn, signature, 64, tag) == ONII_WC_ERR_SIGNATURE);

    char hex[65];
    uint8_t back[32];
    CHECK(onii_wc_peer_id_to_hex(ch.peer, hex) == ONII_WC_OK && strlen(hex) == 64);
    CHECK(onii_wc_peer_id_from_hex(hex, back) == ONII_WC_OK && memcmp(back, ch.peer, 32) == 0);

    onii_wc_session_key_free(ck);
    onii_wc_session_key_free(hk);
    onii_wc_identity_free(client);
    onii_wc_identity_free(host);
    puts("smoke test passed");
    return 0;
}
