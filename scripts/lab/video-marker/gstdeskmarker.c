/* Test-only tracer for the isolated synthetic source and headless decoded sink. */
#include <windows.h>
#include <gst/gst.h>
#include <gst/video/video.h>
#include <string.h>

typedef struct {
    LONG serial;
    LONG seen;
    LONG64 first_tick;
    LONG64 seen_tick;
    LONG marked;
    LONG read;
} Shared;
typedef struct { GstTracer *tracer; Shared *s; gboolean first; } Observation;

typedef struct { GstTracer parent; HANDLE file; Shared *state; } DeskMarker;
typedef struct { GstTracerClass parent; } DeskMarkerClass;

G_DEFINE_TYPE(DeskMarker, desk_marker, GST_TYPE_TRACER)

static LONG64 now_ticks(void) {
    LARGE_INTEGER ticks;
    QueryPerformanceCounter(&ticks);
    return ticks.QuadPart;
}

/* A preamble, event ID, and complementary row reject background motion and stale frames. */
static gboolean marker(GstVideoFrame *f, guint serial, gboolean write) {
    gboolean rgb = GST_VIDEO_INFO_IS_RGB(&f->info);
    if (!rgb && !GST_VIDEO_INFO_IS_YUV(&f->info))
        return FALSE;
    guint components = rgb ? 3 : 1;
    for (guint c = 0; c < components; c++)
        if (GST_VIDEO_FRAME_COMP_DEPTH(f, c) != 8 || GST_VIDEO_FRAME_COMP_PSTRIDE(f, c) <= 0)
            return FALSE;
    const guint w = GST_VIDEO_FRAME_WIDTH(f), h = GST_VIDEO_FRAME_HEIGHT(f);
    for (gint row = 0; row < 2; row++) {
        for (gint col = 0; col < 16; col++) {
            guint word = 0xd300 | (serial & 255);
            gboolean light = ((word >> (15 - col)) & 1) ^ row;
            guint x = (16 + 2 * col) * w / 64, y = (16 + 4 * row) * h / 64;
            if (!write) {
                guint8 value = *(GST_VIDEO_FRAME_COMP_DATA(f, 0)
                       + y * GST_VIDEO_FRAME_COMP_STRIDE(f, 0) + x * GST_VIDEO_FRAME_COMP_PSTRIDE(f, 0));
                if ((light && value < 185) || (!light && value > 68))
                    return FALSE;
                continue;
            }
            for (guint c = 0; c < components; c++) {
                gint stride = GST_VIDEO_FRAME_COMP_STRIDE(f, c);
                gint step = GST_VIDEO_FRAME_COMP_PSTRIDE(f, c);
                guint8 *plane = GST_VIDEO_FRAME_COMP_DATA(f, c);
                for (guint py = y - h / 80; py <= y + h / 80; py++) {
                    guint8 *line = plane + py * stride;
                    for (guint px = x - w / 110; px <= x + w / 110; px++)
                        line[px * step] = light ? 235 : 16;
                }
            }
        }
    }
    return TRUE;
}

static GstPadProbeReturn probe(GstPad *pad, GstPadProbeInfo *info, gpointer data) {
    Observation *obs = data;
    Shared *s = obs->s;
    gboolean write = GST_PAD_IS_SRC(pad);
    LONG64 tick = now_ticks();
    if (!write && !obs->first) {
        InterlockedCompareExchange64(&s->first_tick, tick, 0);
        obs->first = TRUE;
    }
    LONG serial = InterlockedCompareExchange(&s->serial, 0, 0);
    if (!serial || serial == InterlockedCompareExchange(&s->seen, 0, 0))
        return GST_PAD_PROBE_OK;
    GstBuffer *buf = GST_PAD_PROBE_INFO_BUFFER(info);
    if (write && !gst_buffer_is_writable(buf)) {
        buf = gst_buffer_make_writable(buf);
        GST_PAD_PROBE_INFO_DATA(info) = buf;
        if (!buf) return GST_PAD_PROBE_DROP;
    }
    GstVideoInfo vi;
    GstVideoFrame frame;
    GstCaps *caps = gst_pad_get_current_caps(pad);
    gboolean mapped = caps && gst_video_info_from_caps(&vi, caps) &&
        gst_video_frame_map(&frame, &vi, buf, write ? GST_MAP_READWRITE : GST_MAP_READ);
    if (caps) gst_caps_unref(caps);
    if (!mapped) return GST_PAD_PROBE_OK;
    gboolean valid = marker(&frame, serial, write);
    gst_video_frame_unmap(&frame);
    if (write && valid) InterlockedIncrement(&s->marked);
    if (!write) {
        InterlockedIncrement(&s->read);
        if (valid) {
            InterlockedExchange64(&s->seen_tick, tick);
            InterlockedExchange(&s->seen, serial);
        }
    }
    return GST_PAD_PROBE_OK;
}

static void release_observation(gpointer data) {
    Observation *obs = data;
    gst_object_unref(obs->tracer);
    g_free(obs);
}

/* Check the generator before stamping its scaled output immediately before H.264. */
static void changing(GstTracer *self, GstClockTime ts, GstElement *element, GstStateChange transition) {
    if (transition != GST_STATE_CHANGE_NULL_TO_READY) return;
    GstElementFactory *factory = gst_element_get_factory(element);
    if (!factory) return;
    const gchar *kind = gst_plugin_feature_get_name(GST_PLUGIN_FEATURE(factory));
    const gchar *name = GST_OBJECT_NAME(element);
    gboolean source = FALSE;
    if (!strcmp(name, "scale") && !strcmp(kind, "capsfilter")) {
        GstObject *parent = gst_object_get_parent(GST_OBJECT(element));
        GstElement *generator = parent && GST_IS_BIN(parent)
            ? gst_bin_get_by_name(GST_BIN(parent), "source") : NULL;
        GstElementFactory *gf = generator ? gst_element_get_factory(generator) : NULL;
        const gchar *type = gf ? gst_plugin_feature_get_name(GST_PLUGIN_FEATURE(gf)) : "";
        source = !strcmp(type, "videotestsrc") || !strcmp(type, "d3d11testsrc");
        if (generator) gst_object_unref(generator);
        if (parent) gst_object_unref(parent);
    }
    gboolean sink = !strcmp(name, "picture") && !strcmp(kind, "fakesink");
    if (!source && !sink) return;
    GstPad *pad = gst_element_get_static_pad(element, source ? "src" : "sink");
    GQuark tag = g_quark_from_static_string("desk-lab-marker-attached");
    if (g_object_get_qdata(G_OBJECT(pad), tag)) {
        gst_object_unref(pad);
        return;
    }
    g_object_set_qdata(G_OBJECT(pad), tag, GINT_TO_POINTER(1));
    Observation *obs = g_new0(Observation, 1);
    obs->tracer = gst_object_ref(self);
    obs->s = ((DeskMarker *)self)->state;
    gst_pad_add_probe(pad, GST_PAD_PROBE_TYPE_BUFFER, probe, obs, release_observation);
    gst_object_unref(pad);
}

static void dispose(GObject *obj) {
    DeskMarker *self = (DeskMarker *)obj;
    if (self->state) { UnmapViewOfFile(self->state); self->state = NULL; }
    if (self->file) { CloseHandle(self->file); self->file = NULL; }
    G_OBJECT_CLASS(desk_marker_parent_class)->dispose(obj);
}

static void desk_marker_class_init(DeskMarkerClass *klass) {
    G_OBJECT_CLASS(klass)->dispose = dispose;
}

static void desk_marker_init(DeskMarker *self) {
    const char *mapping = g_getenv("DESK_LAB_MARKER_MAP");
    if (!mapping) return;
    self->file = OpenFileMappingA(FILE_MAP_ALL_ACCESS, FALSE, mapping);
    if (!self->file) return;
    self->state = MapViewOfFile(self->file, FILE_MAP_ALL_ACCESS, 0, 0, sizeof(Shared));
    if (self->state)
        gst_tracing_register_hook(GST_TRACER(self), "element-change-state-pre", G_CALLBACK(changing));
}

static gboolean plugin_init(GstPlugin *plugin) {
    return gst_tracer_register(plugin, "deskmarker", desk_marker_get_type());
}

#define PACKAGE "DeskStream lab"
GST_PLUGIN_DEFINE(GST_VERSION_MAJOR, GST_VERSION_MINOR, deskmarker,
    "Isolated DeskStream synthetic latency marker", plugin_init, "1.0", "Proprietary", PACKAGE, "DeskStream local benchmark")
