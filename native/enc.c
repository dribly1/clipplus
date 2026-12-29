// Thin layer over FFmpeg: open a hardware encoder on our D3D11 device, feed it GPU textures,
// and write finished clips. Keeps all FFmpeg struct knowledge on the C side.
#define COBJMACROS
#include <d3d11.h>
#include <stdint.h>
#include <stdio.h>
#include <string.h>
#include <libavcodec/avcodec.h>
#include <libavcodec/bsf.h>
#include <libavformat/avformat.h>
#include <libavutil/channel_layout.h>
#include <libavutil/hwcontext.h>
#include <libavutil/hwcontext_d3d11va.h>
#include <libavutil/mem.h>
#include <libavutil/opt.h>

typedef struct CpEnc {
    AVCodecContext *ctx;
    AVBufferRef *device, *frames;
    AVFrame *frame;
    AVPacket *pkt;
    int hw;
} CpEnc;

typedef struct CpPkt {
    const uint8_t *data;
    int size, key;
    int64_t pts, dts;
} CpPkt;

static void (*g_log)(const char *);
static void log_cb(void *avcl, int level, const char *fmt, va_list vl) {
    if (level > AV_LOG_WARNING || !g_log) return;
    char line[1024];
    int prefix = 1;
    av_log_format_line2(avcl, level, fmt, vl, line, sizeof line, &prefix);
    line[strcspn(line, "\r\n")] = 0;
    g_log(line);
}
void cp_set_log(void (*f)(const char *)) { g_log = f; av_log_set_callback(log_cb); }

static void set_err(char *err, int n, const char *what, int rc) {
    char b[128] = "";
    av_strerror(rc, b, sizeof b);
    snprintf(err, n, "%s: %s", what, b);
}

void cp_enc_close(CpEnc *e) {
    if (!e) return;
    av_packet_free(&e->pkt);
    av_frame_free(&e->frame);
    avcodec_free_context(&e->ctx);
    av_buffer_unref(&e->frames);
    av_buffer_unref(&e->device);
    av_free(e);
}

static int make_device(CpEnc *e, ID3D11Device *dev) {
    e->device = av_hwdevice_ctx_alloc(AV_HWDEVICE_TYPE_D3D11VA);
    if (!e->device) return AVERROR(ENOMEM);
    AVHWDeviceContext *d = (AVHWDeviceContext *)e->device->data;
    ID3D11Device_AddRef(dev);
    ((AVD3D11VADeviceContext *)d->hwctx)->device = dev;
    return av_hwdevice_ctx_init(e->device);
}

static int make_frames(CpEnc *e, int w, int h) {
    e->frames = av_hwframe_ctx_alloc(e->device);
    if (!e->frames) return AVERROR(ENOMEM);
    AVHWFramesContext *f = (AVHWFramesContext *)e->frames->data;
    f->format = AV_PIX_FMT_D3D11;
    f->sw_format = AV_PIX_FMT_NV12;
    f->width = w;
    f->height = h;
    f->initial_pool_size = 0; // individual textures, recycled by the pool
    ((AVD3D11VAFramesContext *)f->hwctx)->BindFlags = D3D11_BIND_RENDER_TARGET;
    return av_hwframe_ctx_init(e->frames);
}

// `opts` is "key=value:key=value"; unknown keys fail the open so typos can't pass silently.
CpEnc *cp_enc_open(const char *name, int w, int h, int fps, int64_t bitrate, int64_t maxrate, int bframes,
                   const char *opts, void *d3d_device, char *err, int errlen) {
    int rc;
    const AVCodec *codec = avcodec_find_encoder_by_name(name);
    if (!codec) { snprintf(err, errlen, "%s is not built in", name); return NULL; }
    CpEnc *e = av_mallocz(sizeof *e);
    e->hw = d3d_device != NULL;
    e->pkt = av_packet_alloc();
    e->frame = av_frame_alloc();
    AVCodecContext *c = e->ctx = avcodec_alloc_context3(codec);
    c->width = w;
    c->height = h;
    c->time_base = (AVRational){1, fps};
    c->framerate = (AVRational){fps, 1};
    c->sample_aspect_ratio = (AVRational){1, 1};
    c->gop_size = fps; // a keyframe every second: clips can start within a second of the request
    c->max_b_frames = bframes;
    c->bit_rate = bitrate;
    c->rc_max_rate = maxrate;
    c->rc_buffer_size = maxrate > INT32_MAX ? INT32_MAX : (int)maxrate;
    c->color_range = AVCOL_RANGE_MPEG;
    c->color_primaries = AVCOL_PRI_BT709;
    c->color_trc = AVCOL_TRC_BT709;
    c->colorspace = AVCOL_SPC_BT709;
    c->chroma_sample_location = AVCHROMA_LOC_LEFT;
    c->flags |= AV_CODEC_FLAG_GLOBAL_HEADER;
    if (e->hw) {
        if ((rc = make_device(e, d3d_device)) < 0) { set_err(err, errlen, "device", rc); goto fail; }
        if ((rc = make_frames(e, w, h)) < 0) { set_err(err, errlen, "frame pool", rc); goto fail; }
        c->pix_fmt = AV_PIX_FMT_D3D11;
        c->sw_pix_fmt = AV_PIX_FMT_NV12;
        c->hw_device_ctx = av_buffer_ref(e->device);
        c->hw_frames_ctx = av_buffer_ref(e->frames);
    } else {
        c->pix_fmt = codec->id == AV_CODEC_ID_MPEG4 ? AV_PIX_FMT_YUV420P : AV_PIX_FMT_NV12;
        c->thread_count = 0;
        if (codec->id == AV_CODEC_ID_MPEG4) { c->flags |= AV_CODEC_FLAG_QSCALE; c->global_quality = 3 * FF_QP2LAMBDA; }
    }
    AVDictionary *d = NULL;
    if (opts && *opts && (rc = av_dict_parse_string(&d, opts, "=", ":", 0)) < 0) { set_err(err, errlen, "options", rc); goto fail; }
    rc = avcodec_open2(c, codec, &d);
    const AVDictionaryEntry *left = av_dict_get(d, "", NULL, AV_DICT_IGNORE_SUFFIX);
    if (rc >= 0 && left) { snprintf(err, errlen, "unknown option %s", left->key); av_dict_free(&d); goto fail; }
    av_dict_free(&d);
    if (rc < 0) { set_err(err, errlen, "open", rc); goto fail; }
    return e;
fail:
    cp_enc_close(e);
    return NULL;
}

// Borrow the next pooled GPU texture to draw into.
int cp_enc_begin_hw(CpEnc *e, void **tex, int *slice) {
    av_frame_unref(e->frame);
    int rc = av_hwframe_get_buffer(e->frames, e->frame, 0);
    if (rc < 0) return rc;
    *tex = e->frame->data[0];
    *slice = (int)(intptr_t)e->frame->data[1];
    return 0;
}

static int submit(CpEnc *e, int64_t pts) {
    AVCodecContext *c = e->ctx;
    e->frame->pts = pts;
    e->frame->color_range = c->color_range;
    e->frame->color_primaries = c->color_primaries;
    e->frame->color_trc = c->color_trc;
    e->frame->colorspace = c->colorspace;
    e->frame->chroma_location = c->chroma_sample_location;
    return avcodec_send_frame(c, e->frame);
}
int cp_enc_send_hw(CpEnc *e, int64_t pts) { return submit(e, pts); }

int cp_enc_send_sw(CpEnc *e, const uint8_t *y, int ys, const uint8_t *uv, int uvs, int64_t pts) {
    AVFrame *f = e->frame;
    int w = e->ctx->width, h = e->ctx->height, rc;
    av_frame_unref(f);
    f->format = e->ctx->pix_fmt;
    f->width = w;
    f->height = h;
    if ((rc = av_frame_get_buffer(f, 0)) < 0) return rc;
    for (int i = 0; i < h; i++) memcpy(f->data[0] + (ptrdiff_t)i * f->linesize[0], y + (ptrdiff_t)i * ys, w);
    for (int i = 0; i < h / 2; i++) {
        const uint8_t *s = uv + (ptrdiff_t)i * uvs;
        uint8_t *a = f->data[1] + (ptrdiff_t)i * f->linesize[1];
        if (f->format == AV_PIX_FMT_NV12) { memcpy(a, s, w); continue; }
        uint8_t *b = f->data[2] + (ptrdiff_t)i * f->linesize[2];
        for (int x = 0; x < w / 2; x++) { a[x] = s[2 * x]; b[x] = s[2 * x + 1]; }
    }
    return submit(e, pts);
}

// 1 = packet returned (valid until the next call), 0 = nothing yet, <0 = error.
int cp_enc_receive(CpEnc *e, CpPkt *out) {
    av_packet_unref(e->pkt);
    int rc = avcodec_receive_packet(e->ctx, e->pkt);
    if (rc == AVERROR(EAGAIN) || rc == AVERROR_EOF) return 0;
    if (rc < 0) return rc;
    out->data = e->pkt->data;
    out->size = e->pkt->size;
    out->key = !!(e->pkt->flags & AV_PKT_FLAG_KEY);
    out->pts = e->pkt->pts;
    out->dts = e->pkt->dts == AV_NOPTS_VALUE ? e->pkt->pts : e->pkt->dts;
    return 1;
}
const uint8_t *cp_enc_extradata(CpEnc *e, int *size) { *size = e->ctx->extradata_size; return e->ctx->extradata; }
int cp_enc_codec_id(CpEnc *e) { return e->ctx->codec_id; }

#define MAX_AUDIO 3
typedef struct CpMux {
    AVFormatContext *fmt;
    AVRational tb;
    int naudio;
    AVCodecContext *aac[MAX_AUDIO];
    int64_t apts[MAX_AUDIO];
    AVPacket *pkt;
    AVFrame *frame;
} CpMux;

static int find_extradata(AVCodecParameters *par, const uint8_t *data, int size) {
    const AVBitStreamFilter *f = av_bsf_get_by_name("extract_extradata");
    AVBSFContext *b = NULL;
    AVPacket *p = av_packet_alloc();
    int rc = av_bsf_alloc(f, &b);
    if (rc >= 0) rc = avcodec_parameters_copy(b->par_in, par);
    if (rc >= 0) rc = av_bsf_init(b);
    if (rc >= 0) rc = av_new_packet(p, size);
    if (rc >= 0) { memcpy(p->data, data, size); rc = av_bsf_send_packet(b, p); }
    if (rc >= 0) rc = av_bsf_receive_packet(b, p);
    if (rc >= 0) {
        size_t n = 0;
        uint8_t *x = av_packet_get_side_data(p, AV_PKT_DATA_NEW_EXTRADATA, &n);
        if (x) {
            par->extradata = av_mallocz(n + AV_INPUT_BUFFER_PADDING_SIZE);
            memcpy(par->extradata, x, n);
            par->extradata_size = (int)n;
        } else rc = AVERROR_INVALIDDATA;
    }
    av_packet_free(&p);
    av_bsf_free(&b);
    return rc;
}

static void mux_free(CpMux *m) {
    for (int i = 0; i < m->naudio; i++) avcodec_free_context(&m->aac[i]);
    if (m->fmt) { avio_closep(&m->fmt->pb); avformat_free_context(m->fmt); }
    av_packet_free(&m->pkt);
    av_frame_free(&m->frame);
    av_free(m);
}

CpMux *cp_mux_open(const char *path, int codec_id, int w, int h, int fps, const uint8_t *extra, int extra_size,
                   const uint8_t *first, int first_size, int naudio, const char *const *names, char *err, int errlen) {
    int rc;
    CpMux *m = av_mallocz(sizeof *m);
    m->pkt = av_packet_alloc();
    m->frame = av_frame_alloc();
    m->tb = (AVRational){1, fps};
    if ((rc = avformat_alloc_output_context2(&m->fmt, NULL, "mp4", path)) < 0) goto fail;
    AVStream *v = avformat_new_stream(m->fmt, NULL);
    AVCodecParameters *p = v->codecpar;
    p->codec_type = AVMEDIA_TYPE_VIDEO;
    p->codec_id = codec_id;
    p->codec_tag = codec_id == AV_CODEC_ID_HEVC ? MKTAG('h', 'v', 'c', '1') : 0;
    p->format = AV_PIX_FMT_YUV420P;
    p->width = w;
    p->height = h;
    p->sample_aspect_ratio = v->sample_aspect_ratio = (AVRational){1, 1};
    p->color_range = AVCOL_RANGE_MPEG;
    p->color_primaries = AVCOL_PRI_BT709;
    p->color_trc = AVCOL_TRC_BT709;
    p->color_space = AVCOL_SPC_BT709;
    p->chroma_location = AVCHROMA_LOC_LEFT;
    p->framerate = v->avg_frame_rate = v->r_frame_rate = (AVRational){fps, 1};
    v->time_base = m->tb;
    if (extra_size > 0) {
        p->extradata = av_mallocz(extra_size + AV_INPUT_BUFFER_PADDING_SIZE);
        memcpy(p->extradata, extra, extra_size);
        p->extradata_size = extra_size;
    } else if ((rc = find_extradata(p, first, first_size)) < 0) goto fail;
    for (int i = 0; i < naudio && i < MAX_AUDIO; i++) {
        AVCodecContext *a = m->aac[i] = avcodec_alloc_context3(avcodec_find_encoder(AV_CODEC_ID_AAC));
        m->naudio = i + 1;
        a->sample_rate = 48000;
        a->sample_fmt = AV_SAMPLE_FMT_FLTP;
        a->bit_rate = 320000;
        a->time_base = (AVRational){1, 48000};
        av_channel_layout_default(&a->ch_layout, 2);
        a->flags |= AV_CODEC_FLAG_GLOBAL_HEADER;
        if ((rc = avcodec_open2(a, NULL, NULL)) < 0) goto fail;
        AVStream *s = avformat_new_stream(m->fmt, NULL);
        s->time_base = a->time_base;
        s->disposition = i == 0 ? AV_DISPOSITION_DEFAULT : 0;
        av_dict_set(&s->metadata, "title", names[i], 0);
        av_dict_set(&s->metadata, "handler_name", names[i], 0);
        if ((rc = avcodec_parameters_from_context(s->codecpar, a)) < 0) goto fail;
    }
    if ((rc = avio_open(&m->fmt->pb, path, AVIO_FLAG_WRITE)) < 0) goto fail;
    AVDictionary *o = NULL;
    av_dict_set(&o, "movflags", "+faststart+write_colr", 0);
    av_dict_set_int(&o, "video_track_timescale", fps * 1000, 0);
    rc = avformat_write_header(m->fmt, &o);
    av_dict_free(&o);
    if (rc < 0) goto fail;
    return m;
fail:
    set_err(err, errlen, "mp4", rc);
    mux_free(m);
    return NULL;
}

int cp_mux_video(CpMux *m, const uint8_t *data, int size, int64_t pts, int64_t dts, int key) {
    int rc = av_new_packet(m->pkt, size);
    if (rc < 0) return rc;
    memcpy(m->pkt->data, data, size);
    m->pkt->stream_index = 0;
    m->pkt->pts = pts;
    m->pkt->dts = dts;
    m->pkt->duration = 1;
    m->pkt->flags = key ? AV_PKT_FLAG_KEY : 0;
    av_packet_rescale_ts(m->pkt, m->tb, m->fmt->streams[0]->time_base);
    return av_interleaved_write_frame(m->fmt, m->pkt);
}

static int drain_audio(CpMux *m, int t) {
    int rc;
    while ((rc = avcodec_receive_packet(m->aac[t], m->pkt)) >= 0) {
        m->pkt->stream_index = t + 1;
        av_packet_rescale_ts(m->pkt, m->aac[t]->time_base, m->fmt->streams[t + 1]->time_base);
        if ((rc = av_interleaved_write_frame(m->fmt, m->pkt)) < 0) return rc;
    }
    return rc == AVERROR(EAGAIN) || rc == AVERROR_EOF ? 0 : rc;
}

// Interleaved stereo float, at most 1024 frames per call (fewer only for the last one).
int cp_mux_audio(CpMux *m, int t, const float *pcm, int n) {
    AVCodecContext *a = m->aac[t];
    AVFrame *f = m->frame;
    int rc;
    av_frame_unref(f);
    f->format = a->sample_fmt;
    f->nb_samples = n;
    f->sample_rate = a->sample_rate;
    av_channel_layout_copy(&f->ch_layout, &a->ch_layout);
    if ((rc = av_frame_get_buffer(f, 0)) < 0) return rc;
    for (int i = 0; i < n; i++) {
        ((float *)f->data[0])[i] = pcm[2 * i];
        ((float *)f->data[1])[i] = pcm[2 * i + 1];
    }
    f->pts = m->apts[t];
    m->apts[t] += n;
    if ((rc = avcodec_send_frame(a, f)) < 0) return rc;
    return drain_audio(m, t);
}

int cp_mux_close(CpMux *m) {
    int rc = 0;
    for (int i = 0; i < m->naudio && rc >= 0; i++) {
        rc = avcodec_send_frame(m->aac[i], NULL);
        if (rc >= 0) rc = drain_audio(m, i);
    }
    int t = av_write_trailer(m->fmt);
    if (rc >= 0) rc = t;
    if (m->fmt->pb && m->fmt->pb->error < 0) rc = m->fmt->pb->error;
    mux_free(m);
    return rc;
}
