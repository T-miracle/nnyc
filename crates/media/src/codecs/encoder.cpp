#include "video.hpp"
#include <chrono>
#include <cstring>
#include <deque>

// Per-submission wall times. Readback is part of preparation, not an extra
// pipeline stage; these counters never retain captured pixels or input events.
struct EncodeStages {
  double prepare_ms = 0, readback_ms = 0, submit_ms = 0, receive_ms = 0;
};
struct StageTimer {
  double &total;
  std::chrono::steady_clock::time_point start = std::chrono::steady_clock::now();
  explicit StageTimer(double &value) : total(value) {}
  ~StageTimer() {
    total += std::chrono::duration<double, std::milli>(
                 std::chrono::steady_clock::now() - start).count();
  }
};

// Last constructor failure on this encoder-probing thread. Only numeric stages
// and API error codes cross the diagnostic ABI; no frame or input data is kept.
static thread_local int open_stage = 0, open_error = 0;
static int failed_open(int stage, int code) {
  open_stage = stage;
  open_error = code;
  return code;
}
extern "C" int desk_encoder_open_error(int *stage) {
  *stage = open_stage;
  return open_error;
}

struct PacketDeleter {
  void operator()(AVPacket *packet) const { av_packet_free(&packet); }
};
using PendingPacket = std::unique_ptr<AVPacket, PacketDeleter>;

struct Encoder : MediaCodec {
  int64_t pts = 0;
  EncodeStages stages;
  // Payload bytes read from GPU memory for the last input (row padding excluded).
  uint64_t readback_bytes = 0;
  ComPtr<ID3D11Texture2D> staging;
  // CPU-input codecs still benefit from GPU scaling/conversion. Reuse one NV12
  // output and staging surface; never queue extra pictures behind capture.
  ComPtr<ID3D11Texture2D> nv12, nv12_staging;
  ComPtr<ID3D11Device> conversion_device;
  VideoBlit nv12_blit;
  int conversion_error = 0;
  // A QSV rate reset can release several older pictures at once. Keep their
  // order across the single-packet FFI without dropping an H.264 reference.
  std::deque<PendingPacket> pending;

  int receive_pending() {
    StageTimer timer(stages.receive_ms);
    for (;;) {
      PendingPacket next(av_packet_alloc());
      if (!next)
        return AVERROR(ENOMEM);
      int rc = avcodec_receive_packet(ctx, next.get());
      if (rc == AVERROR(EAGAIN) || rc == AVERROR_EOF)
        return 0;
      if (rc < 0)
        return rc;
      // Normal low-delay encoders retain only a few pictures. Do not let a
      // broken driver grow an unbounded queue behind the capture consumer.
      if (pending.size() >= 64)
        return AVERROR(ENOBUFS);
      pending.push_back(std::move(next));
    }
  }
  // Wrap the device which owns the selected output. The encoder receives an
  // NV12 surface from its own reference-counted pool, never the duplication
  // surface.
  int gpu_frames(ID3D11Texture2D *texture, bool qsv) {
    AVBufferRef *dev = av_hwdevice_ctx_alloc(AV_HWDEVICE_TYPE_D3D11VA);
    if (!dev)
      return failed_open(1, AVERROR(ENOMEM));
    auto *hw = static_cast<AVD3D11VADeviceContext *>(
        reinterpret_cast<AVHWDeviceContext *>(dev->data)->hwctx);
    texture->GetDevice(&hw->device);
    ComPtr<ID3D10Multithread> protected_device;
    if (qsv && SUCCEEDED(hw->device->QueryInterface(IID_PPV_ARGS(&protected_device))))
      protected_device->SetMultithreadProtected(TRUE);
    int rc = av_hwdevice_ctx_init(dev);
    if (rc < 0) failed_open(2, rc);
    if (rc >= 0 && qsv) {
      AVBufferRef *intel = nullptr;
      rc = av_hwdevice_ctx_create_derived(&intel, AV_HWDEVICE_TYPE_QSV, dev, 0);
      if (rc < 0) failed_open(3, rc);
      av_buffer_unref(&dev);
      dev = intel;
    }
    if (rc >= 0)
      ctx->hw_frames_ctx = av_hwframe_ctx_alloc(dev);
    av_buffer_unref(&dev);
    if (rc < 0) return rc;
    if (!ctx->hw_frames_ctx) return failed_open(4, AVERROR(ENOMEM));
    auto *frames =
        reinterpret_cast<AVHWFramesContext *>(ctx->hw_frames_ctx->data);
    frames->format = qsv ? AV_PIX_FMT_QSV : AV_PIX_FMT_D3D11;
    frames->sw_format = AV_PIX_FMT_NV12;
    frames->width = ctx->width;
    frames->height = ctx->height;
    // Dynamic QSV pools require oneVPL GPU runtime 2.9+. A bounded fixed pool
    // also supports older Intel Media SDK drivers; async_depth remains one.
    if (qsv) frames->initial_pool_size = 16;
    if (!qsv)
      static_cast<AVD3D11VAFramesContext *>(frames->hwctx)->BindFlags = D3D11_BIND_RENDER_TARGET;
    rc = av_hwframe_ctx_init(ctx->hw_frames_ctx);
    return rc < 0 ? failed_open(5, rc) : rc;
  }
  bool read_nv12(ID3D11Texture2D *texture, int sw, int sh) {
    ComPtr<ID3D11Device> device;
    texture->GetDevice(&device);
    if (conversion_device.Get() != device.Get()) {
      conversion_device = device;
      nv12.Reset();
      nv12_staging.Reset();
      nv12_blit = VideoBlit{};
      conversion_error = 0;
    }
    // Unsupported adapters keep the existing BGRA fallback, without retrying
    // expensive video-processor creation on every frame.
    if (conversion_error < 0) return false;
    HRESULT hr;
    if (!nv12) {
      D3D11_TEXTURE2D_DESC desc{};
      desc.Width = ctx->width;
      desc.Height = ctx->height;
      desc.MipLevels = desc.ArraySize = desc.SampleDesc.Count = 1;
      desc.Format = DXGI_FORMAT_NV12;
      desc.Usage = D3D11_USAGE_DEFAULT;
      desc.BindFlags = D3D11_BIND_RENDER_TARGET;
      hr = device->CreateTexture2D(&desc, nullptr, &nv12);
      if (SUCCEEDED(hr)) {
        desc.Usage = D3D11_USAGE_STAGING;
        desc.BindFlags = 0;
        desc.CPUAccessFlags = D3D11_CPU_ACCESS_READ;
        hr = device->CreateTexture2D(&desc, nullptr, &nv12_staging);
      }
      if (FAILED(hr)) { conversion_error = hr; return false; }
    }
    hr = nv12_blit.draw(texture, 0, sw, sh, nv12.Get(), 0, false, SdrYuv{});
    if (FAILED(hr)) { conversion_error = hr; return false; }
    ComPtr<ID3D11DeviceContext> immediate;
    device->GetImmediateContext(&immediate);
    StageTimer readback(stages.readback_ms);
    immediate->CopyResource(nv12_staging.Get(), nv12.Get());
    D3D11_MAPPED_SUBRESOURCE mapped{};
    hr = immediate->Map(nv12_staging.Get(), 0, D3D11_MAP_READ, 0, &mapped);
    if (FAILED(hr)) { conversion_error = hr; return false; }
    auto *source = static_cast<const uint8_t *>(mapped.pData);
    for (int y = 0; y < ctx->height; ++y)
      std::memcpy(frame->data[0] + size_t(y) * frame->linesize[0],
                  source + size_t(y) * mapped.RowPitch, ctx->width);
    source += size_t(ctx->height) * mapped.RowPitch;
    for (int y = 0; y < ctx->height / 2; ++y)
      std::memcpy(frame->data[1] + size_t(y) * frame->linesize[1],
                  source + size_t(y) * mapped.RowPitch, ctx->width);
    immediate->Unmap(nv12_staging.Get(), 0);
    readback_bytes = uint64_t(ctx->width) * ctx->height * 3 / 2;
    return true;
  }
  int fill(const uint8_t *pixels, ID3D11Texture2D *texture, int sw, int sh) {
    readback_bytes = 0;
    av_frame_unref(frame);
    frame->format = ctx->pix_fmt;
    frame->width = ctx->width;
    frame->height = ctx->height;
    frame->colorspace = ctx->colorspace;
    frame->color_range = ctx->color_range;
    frame->color_primaries = ctx->color_primaries;
    frame->color_trc = ctx->color_trc;
    if (ctx->pix_fmt == AV_PIX_FMT_D3D11 || ctx->pix_fmt == AV_PIX_FMT_QSV) {
      if (!texture)
        return -1;
      int rc = av_hwframe_get_buffer(ctx->hw_frames_ctx, frame, 0);
      if (rc < 0)
        return rc;
      AVFrame *surface = frame;
      if (ctx->pix_fmt == AV_PIX_FMT_QSV) {
        // Map QSV's own aligned video-memory surface to D3D11; this maps a
        // handle, never reads pixels back to the CPU or reallocates the encoder.
        av_frame_unref(transfer);
        transfer->format = AV_PIX_FMT_D3D11;
        rc = av_hwframe_map(transfer, frame, AV_HWFRAME_MAP_WRITE | AV_HWFRAME_MAP_OVERWRITE | AV_HWFRAME_MAP_DIRECT);
        if (rc < 0) return rc;
        surface = transfer;
      }
      return blit.draw(texture, 0, sw, sh,
                       reinterpret_cast<ID3D11Texture2D *>(surface->data[0]),
                       UINT(uintptr_t(surface->data[1])), false, SdrYuv{}, ctx->width, ctx->height);
    }
    int rc = av_frame_get_buffer(frame, 32);
    if (rc < 0)
      return rc;
    if (texture && ctx->pix_fmt == AV_PIX_FMT_NV12 && read_nv12(texture, sw, sh))
      return 0;
    int stride = sw * 4;
    D3D11_MAPPED_SUBRESOURCE mapped{};
    ComPtr<ID3D11DeviceContext> immediate;
    if (texture) {
      ComPtr<ID3D11Device> device;
      texture->GetDevice(&device);
      device->GetImmediateContext(&immediate);
      if (staging) {
        ComPtr<ID3D11Device> previous;
        staging->GetDevice(&previous);
        if (previous.Get() != device.Get())
          staging.Reset();
      }
      if (!staging) {
        D3D11_TEXTURE2D_DESC desc{};
        texture->GetDesc(&desc);
        desc.Usage = D3D11_USAGE_STAGING;
        desc.CPUAccessFlags = D3D11_CPU_ACCESS_READ;
        desc.MiscFlags = 0;
        desc.BindFlags = 0;
        if (FAILED(device->CreateTexture2D(&desc, nullptr, &staging)))
          return -1;
      }
      {
        StageTimer readback(stages.readback_ms);
        immediate->CopyResource(staging.Get(), texture);
        if (FAILED(immediate->Map(staging.Get(), 0, D3D11_MAP_READ, 0, &mapped)))
          return -1;
      }
      pixels = static_cast<uint8_t *>(mapped.pData);
      stride = mapped.RowPitch;
      readback_bytes = uint64_t(sw) * sh * 4;
    }
    scale = sws_getCachedContext(scale, sw, sh, AV_PIX_FMT_BGRA, ctx->width,
                                 ctx->height, ctx->pix_fmt, SWS_FAST_BILINEAR,
                                 nullptr, nullptr, nullptr);
    const uint8_t *planes[4] = {pixels};
    int pitches[4] = {stride};
    rc = SdrYuv{}.configure(scale, false) >= 0
             ? sws_scale(scale, planes, pitches, 0, sh, frame->data,
                         frame->linesize)
             : -1;
    if (texture)
      immediate->Unmap(staging.Get(), 0);
    return rc < 0 ? rc : 0;
  }
};

extern "C" Encoder *desk_encoder_new(const char *name, int w, int h, int fps,
                                     int kbps, ID3D11Texture2D *gpu) {
  open_stage = open_error = 0;
  const AVCodec *codec = avcodec_find_encoder_by_name(name);
  if (!codec) {
    failed_open(1, AVERROR_ENCODER_NOT_FOUND);
    return nullptr;
  }
  auto e = std::make_unique<Encoder>();
  e->ctx = avcodec_alloc_context3(codec);
  if (!e->ready()) {
    failed_open(1, AVERROR(ENOMEM));
    return nullptr;
  }
  auto *c = e->ctx;
  c->width = w;
  c->height = h;
  c->colorspace = AVCOL_SPC_BT709;
  c->color_range = AVCOL_RANGE_MPEG;
  c->color_primaries = AVCOL_PRI_BT709;
  c->color_trc = AVCOL_TRC_IEC61966_2_1;
  c->time_base = {1, fps};
  c->framerate = {fps, 1};
  c->bit_rate = int64_t(kbps) * 1000;
  c->rc_max_rate = c->bit_rate;
  c->rc_buffer_size = int(c->bit_rate / 2);
  c->gop_size = fps;
  c->max_b_frames = 0;
  c->flags |= AV_CODEC_FLAG_LOW_DELAY;
  bool nv = !strcmp(name, "h264_nvenc"), amf = !strcmp(name, "h264_amf"),
       qsv = !strcmp(name, "h264_qsv");
  c->pix_fmt = (nv || amf || qsv) ? AV_PIX_FMT_NV12 : AV_PIX_FMT_YUV420P;
  if (gpu && (nv || amf || qsv)) {
    c->pix_fmt = qsv ? AV_PIX_FMT_QSV : AV_PIX_FMT_D3D11;
    if (e->gpu_frames(gpu, qsv) < 0)
      return nullptr;
  }
  AVDictionary *opts = nullptr;
  auto opt = [&](const char *k, const char *v) { av_dict_set(&opts, k, v, 0); };
  if (nv) {
    opt("preset", "p2");
    opt("tune", "ull");
    opt("rc", "cbr");
    opt("zerolatency", "1");
    opt("forced-idr", "1");
    opt("delay", "0");
  }
  if (amf) {
    opt("usage", "ultralowlatency");
    opt("rc", "cbr");
    opt("header_insertion_mode", "idr");
  }
  if (qsv) {
    opt("async_depth", "1");
    opt("look_ahead", "0");
    opt("forced_idr", "1");
  }
  if (!nv && !amf && !qsv) {
    opt("allow_skip_frames", "1");
    c->thread_count = 2;
  }
  int rc = avcodec_open2(c, codec, &opts);
  av_dict_free(&opts);
  if (rc < 0) failed_open(6, rc);
  return rc >= 0 ? e.release() : nullptr;
}
extern "C" void desk_encoder_free(Encoder *e) { delete e; }
extern "C" uint64_t desk_encoder_readback_bytes(Encoder *e) { return e->readback_bytes; }
extern "C" int desk_encoder_conversion_error(Encoder *e) { return e->conversion_error; }
extern "C" void desk_encoder_stages(Encoder *e, EncodeStages *out) { *out = e->stages; }
// FFmpeg's NVENC and QSV wrappers read these fields on frame submission and
// reconfigure the running encoder. AMF and OpenH264 read them only at open.
extern "C" void desk_encoder_rate(Encoder *e, int kbps) {
  e->ctx->bit_rate = int64_t(kbps) * 1000;
  e->ctx->rc_max_rate = e->ctx->bit_rate;
  e->ctx->rc_buffer_size = int(e->ctx->bit_rate / 2);
}
// Encoders can delay or skip inputs. Use the packet's original capture PTS for per-frame metadata.
extern "C" int64_t desk_encoder_packet_pts(Encoder *e) { return e->packet->pts; }
// Exercise FFmpeg's pending-output contract with a real codec in Rust tests.
extern "C" int desk_test_encoder_pending(Encoder *e, const uint8_t *pixels,
                                         int width, int height) {
  int rc = e->fill(pixels, nullptr, width, height);
  if (rc < 0)
    return rc;
  e->frame->pts = e->pts++;
  e->frame->pict_type = AV_PICTURE_TYPE_I;
  return avcodec_send_frame(e->ctx, e->frame);
}
extern "C" int desk_encode(Encoder *e, const uint8_t *pixels,
                           ID3D11Texture2D *tex, int sw, int sh, bool key,
                           const uint8_t **bytes, int *size, int *idr) {
  e->stages = {};
  int rc;
  {
    StageTimer prepare(e->stages.prepare_ms);
    rc = e->fill(pixels, tex, sw, sh);
  }
  if (rc < 0)
    return rc;
  e->frame->pts = e->pts++;
  e->frame->pict_type = key ? AV_PICTURE_TYPE_I : AV_PICTURE_TYPE_NONE;
  auto submit = [&]() {
    StageTimer timer(e->stages.submit_ms);
    return avcodec_send_frame(e->ctx, e->frame);
  };
  rc = submit();
  if (rc == AVERROR(EAGAIN)) {
    // EAGAIN means this input has not been accepted. Drain the codec and
    // resubmit the same pixels and PTS, without resetting its prediction chain.
    if ((rc = e->receive_pending()) < 0)
      return rc;
    rc = submit();
  }
  if (rc < 0)
    return rc;
  if ((rc = e->receive_pending()) < 0)
    return rc;
  if (e->pending.empty())
    return 0;
  av_packet_unref(e->packet);
  av_packet_move_ref(e->packet, e->pending.front().get());
  e->pending.pop_front();
  *bytes = e->packet->data;
  *size = e->packet->size;
  *idr = !!(e->packet->flags & AV_PKT_FLAG_KEY);
  return 1;
}
