// Keep libvpx's versioned structs, macros and variadic controls in C.
#include <stdint.h>
#include <stdlib.h>
#include <vpx/vp8cx.h>
#include <vpx/vpx_decoder.h>
#include <vpx/vp8dx.h>

typedef struct {
    vpx_codec_ctx_t ctx;
    vpx_codec_enc_cfg_t cfg;
    vpx_codec_pts_t pts;
    vpx_image_t *input;
    const vpx_image_t *output;
} desk_vpx;

void desk_vpx_free(desk_vpx *codec) {
    if (codec->input) vpx_img_free(codec->input);
    vpx_codec_destroy(&codec->ctx);
    free(codec);
}

desk_vpx *desk_vpx_encoder(unsigned w, unsigned h) {
    desk_vpx *enc = calloc(1, sizeof(*enc));
    if (!enc) return NULL;
    vpx_codec_enc_cfg_t *cfg = &enc->cfg;
    if (vpx_codec_enc_config_default(vpx_codec_vp9_cx(), cfg, 0)) {
        free(enc);
        return NULL;
    }
    cfg->g_w = w;
    cfg->g_h = h;
    cfg->g_threads = 4;
    cfg->g_timebase.num = 1;
    cfg->g_timebase.den = 90000;
    cfg->g_lag_in_frames = 0;
    cfg->rc_end_usage = VPX_CBR;
    cfg->rc_target_bitrate = 2000;
    cfg->rc_dropframe_thresh = 0;
    cfg->rc_buf_sz = 600;
    cfg->rc_buf_initial_sz = 400;
    cfg->rc_buf_optimal_sz = 400;
    cfg->kf_mode = VPX_KF_DISABLED;
    if (vpx_codec_enc_init(&enc->ctx, vpx_codec_vp9_cx(), cfg, 0)) {
        free(enc);
        return NULL;
    }
    enc->input = vpx_img_alloc(NULL, VPX_IMG_FMT_I420, w, h, 32);
    if (!enc->input ||
        vpx_codec_control(&enc->ctx, VP8E_SET_CPUUSED, 8) ||
        vpx_codec_control(&enc->ctx, VP9E_SET_ROW_MT, 1u) ||
        vpx_codec_control(&enc->ctx, VP9E_SET_TILE_COLUMNS, 2) ||
        vpx_codec_control(&enc->ctx, VP9E_SET_TUNE_CONTENT, VP9E_CONTENT_SCREEN)) {
        desk_vpx_free(enc);
        return NULL;
    }
    return enc;
}

// BT.601 studio range. Average each chroma block, including partial blocks
// on odd edges. Scaling is fused with conversion to avoid a full BGRA copy.
static void to_i420(vpx_image_t *dst, const uint8_t *src, unsigned w, unsigned h) {
    const unsigned W = dst->d_w, H = dst->d_h;
    for (unsigned y = 0; y < H; y += 2) {
        for (unsigned x = 0; x < W; x += 2) {
            int sum_u = 0, sum_v = 0, n = 0;
            for (unsigned j = y; j < y + 2 && j < H; ++j) {
                size_t sy = (uint64_t)j * h / H;
                for (unsigned i = x; i < x + 2 && i < W; ++i) {
                    size_t sx = (uint64_t)i * w / W;
                    const uint8_t *p = src + 4 * (sy * w + sx);
                    int b = p[0], g = p[1], r = p[2];
                    dst->planes[0][j * dst->stride[0] + i] =
                        16 + (66*r + 129*g + 25*b + 128) / 256;
                    sum_u += -38*r - 74*g + 112*b;
                    sum_v += 112*r - 94*g - 18*b;
                    ++n;
                }
            }
            dst->planes[1][y/2 * dst->stride[1] + x/2] = 128 + sum_u / (256*n);
            dst->planes[2][y/2 * dst->stride[2] + x/2] = 128 + sum_v / (256*n);
        }
    }
}

int desk_vpx_encode(desk_vpx *enc, const uint8_t *src, unsigned w, unsigned h,
                    int force, unsigned bitrate, unsigned fps,
                    const uint8_t **bytes, size_t *len, int *key) {
    if (enc->cfg.rc_target_bitrate != bitrate / 1000) {
        vpx_codec_enc_cfg_t cfg = enc->cfg;
        cfg.rc_target_bitrate = bitrate / 1000;
        if (vpx_codec_enc_config_set(&enc->ctx, &cfg)) return -1;
        enc->cfg = cfg;
    }
    to_i420(enc->input, src, w, h);
    unsigned duration = 90000 / fps;
    if (vpx_codec_encode(&enc->ctx, enc->input, enc->pts, duration,
                         force ? VPX_EFLAG_FORCE_KF : 0, VPX_DL_REALTIME)) return -1;
    enc->pts += duration;
    vpx_codec_iter_t it = NULL;
    const vpx_codec_cx_pkt_t *pkt;
    while ((pkt = vpx_codec_get_cx_data(&enc->ctx, &it))) {
        if (pkt->kind != VPX_CODEC_CX_FRAME_PKT) continue;
        *bytes = pkt->data.frame.buf;
        *len = pkt->data.frame.sz;
        *key = !!(pkt->data.frame.flags & VPX_FRAME_IS_KEY);
        return 0;
    }
    return -1;
}

// Bound reference allocations even if an inter frame signals a resize.
static int get_buffer(void *priv, size_t size, vpx_codec_frame_buffer_t *fb) {
    (void)priv;
    if (size > 5 * 1024 * 1024) return -1;
    fb->size = size;
    fb->data = calloc(1, size);
    return fb->data ? 0 : -1;
}

static int release_buffer(void *priv, vpx_codec_frame_buffer_t *fb) {
    (void)priv;
    free(fb->data);
    fb->data = NULL;
    return 0;
}

desk_vpx *desk_vpx_decoder(void) {
    desk_vpx *dec = calloc(1, sizeof(*dec));
    if (!dec) return NULL;
    vpx_codec_dec_cfg_t cfg = { 4, 0, 0 };
    if (vpx_codec_dec_init(&dec->ctx, vpx_codec_vp9_dx(), &cfg, 0)) {
        free(dec);
        return NULL;
    }
    if (vpx_codec_set_frame_buffer_functions(&dec->ctx, get_buffer, release_buffer, NULL)) {
        desk_vpx_free(dec);
        return NULL;
    }
    return dec;
}

int desk_vpx_decode(desk_vpx *dec, const uint8_t *src, unsigned len,
                    unsigned *w, unsigned *h) {
    vpx_codec_stream_info_t info = {0};
    info.sz = sizeof(info);
    if (vpx_codec_peek_stream_info(vpx_codec_vp9_dx(), src, len, &info) ||
        info.w > *w || info.h > *h) return -1;
    if (vpx_codec_decode(&dec->ctx, src, len, NULL, 0)) return -1;
    vpx_codec_iter_t it = NULL;
    const vpx_image_t *img = vpx_codec_get_frame(&dec->ctx, &it);
    if (!img || img->fmt != VPX_IMG_FMT_I420 || img->d_w > *w || img->d_h > *h)
        return -1;
    *w = img->d_w;
    *h = img->d_h;
    dec->output = img;
    return 0;
}

static uint8_t clip(int x) {
    return x < 0 ? 0 : (x > 255 ? 255 : (uint8_t)x);
}

void desk_vpx_bgra(const desk_vpx *dec, uint8_t *dst) {
    const vpx_image_t *img = dec->output;
    for (unsigned y = 0; y < img->d_h; ++y) {
        for (unsigned x = 0; x < img->d_w; ++x) {
            int luma = img->planes[0][y * img->stride[0] + x];
            int u = img->planes[1][y/2 * img->stride[1] + x/2] - 128;
            int v = img->planes[2][y/2 * img->stride[2] + x/2] - 128;
            int c = 298 * (luma - 16) + 128;
            *dst++ = clip((c + 516*u) / 256);
            *dst++ = clip((c - 100*u - 208*v) / 256);
            *dst++ = clip((c + 409*v) / 256);
            *dst++ = 255;
        }
    }
}
