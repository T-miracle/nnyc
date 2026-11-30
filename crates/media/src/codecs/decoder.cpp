#include "video.hpp"
#include <cstring>

struct Decoder : MediaCodec {
  ComPtr<ID3D11Device> device;
  ComPtr<ID3D11DeviceContext> immediate;
  ComPtr<IDXGISwapChain> chain;
  HWND hwnd = nullptr;
  UINT width = 0, height = 0;
  std::vector<uint8_t> bgra;
  // The decode candidate can be corrupt or a private codec probe. Resizing
  // may only repaint a frame that already passed validation and presentation.
  AVFrame *shown = av_frame_alloc();
  ~Decoder() { av_frame_free(&shown); }
  int cpu_frame(AVFrame **image, AVFrame *source = nullptr) {
    if (!source) source = frame;
    *image = source;
    if (source->format != AV_PIX_FMT_D3D11)
      return 0;
    av_frame_unref(transfer);
    int rc = av_hwframe_transfer_data(transfer, source, 0);
    if (rc >= 0)
      *image = transfer;
    return rc;
  }
  HRESULT graphics_device() {
    if (!device) {
      auto create = [&](D3D_DRIVER_TYPE type) {
        return D3D11CreateDevice(
            nullptr, type, nullptr, D3D11_CREATE_DEVICE_BGRA_SUPPORT, nullptr,
            0, D3D11_SDK_VERSION, device.ReleaseAndGetAddressOf(), nullptr,
            immediate.ReleaseAndGetAddressOf());
      };
      if (FAILED(create(D3D_DRIVER_TYPE_HARDWARE)) &&
          FAILED(create(D3D_DRIVER_TYPE_WARP)))
        return E_FAIL;
    }
    if (!immediate)
      device->GetImmediateContext(&immediate);
    return S_OK;
  }
  HRESULT window(UINT w, UINT h) {
    if (!chain) {
      if (FAILED(graphics_device()))
        return E_FAIL;
      ComPtr<IDXGIDevice> dx;
      ComPtr<IDXGIAdapter> adapter;
      ComPtr<IDXGIFactory2> factory;
      if (FAILED(device.As(&dx)) || FAILED(dx->GetAdapter(&adapter)) ||
          FAILED(adapter->GetParent(IID_PPV_ARGS(&factory))))
        return E_FAIL;
      DXGI_SWAP_CHAIN_DESC1 desc{};
      desc.Width = w;
      desc.Height = h;
      desc.Format = DXGI_FORMAT_B8G8R8A8_UNORM;
      desc.SampleDesc.Count = 1;
      desc.BufferUsage = DXGI_USAGE_RENDER_TARGET_OUTPUT;
      desc.BufferCount = 2;
      desc.SwapEffect = DXGI_SWAP_EFFECT_FLIP_DISCARD;
      ComPtr<IDXGISwapChain1> sc;
      HRESULT hr = factory->CreateSwapChainForHwnd(device.Get(), hwnd, &desc,
                                                   nullptr, nullptr, &sc);
      if (FAILED(hr))
        return hr;
      sc.As(&chain);
      ComPtr<IDXGISwapChain3> color_chain;
      UINT support = 0;
      const auto desktop_sdr = DXGI_COLOR_SPACE_RGB_FULL_G22_NONE_P709;
      if (SUCCEEDED(sc.As(&color_chain)) &&
          SUCCEEDED(
              color_chain->CheckColorSpaceSupport(desktop_sdr, &support)) &&
          (support & DXGI_SWAP_CHAIN_COLOR_SPACE_SUPPORT_FLAG_PRESENT))
        color_chain->SetColorSpace1(desktop_sdr);
      factory->MakeWindowAssociation(hwnd, DXGI_MWA_NO_ALT_ENTER);
    } else if (w != width || h != height) {
      HRESULT hr = chain->ResizeBuffers(0, w, h, DXGI_FORMAT_UNKNOWN, 0);
      if (FAILED(hr))
        return hr;
    }
    width = w;
    height = h;
    return S_OK;
  }
  int present(bool repaint = false) {
    if (!hwnd)
      return 1;
    RECT r{};
    if (!GetClientRect(hwnd, &r))
      return -1;
    if (r.right < 1 || r.bottom < 1)
      return 0;
    HRESULT hr = window(r.right, r.bottom);
    if (FAILED(hr))
      return hr;
    ComPtr<ID3D11Texture2D> target;
    if (FAILED(hr = chain->GetBuffer(0, IID_PPV_ARGS(&target))))
      return hr;
    if (render(target.Get(), width, height, repaint ? shown : frame) < 0)
      return -1;
    hr = chain->Present(0, 0);
    if (FAILED(hr)) return hr;
    if (!repaint) {
      av_frame_unref(shown);
      int rc = av_frame_ref(shown, frame);
      if (rc < 0) return rc;
    }
    return 1;
  }
  // Repaint the last decoded picture when the local window changes size. This
  // must not flush H.264 references or wait for the host to send another frame.
  int refresh_surface() {
    if (!hwnd || shown->width <= 0 || shown->height <= 0)
      return 0;
    RECT r{};
    if (!GetClientRect(hwnd, &r))
      return -1;
    if (r.right < 1 || r.bottom < 1 ||
        (UINT(r.right) == width && UINT(r.bottom) == height))
      return 0;
    return present(true);
  }
  int render(ID3D11Texture2D *target, UINT width, UINT height, AVFrame *source = nullptr) {
    if (!source) source = frame;
    const auto color = SdrYuv::from_frame(source);
    if (source->format != AV_PIX_FMT_D3D11 ||
        FAILED(blit.draw(reinterpret_cast<ID3D11Texture2D *>(source->data[0]),
                         UINT(uintptr_t(source->data[1])), source->width,
                         source->height, target, 0, true, color))) {
      AVFrame *src = nullptr;
      if (cpu_frame(&src, source) < 0)
        return -1;
      double ratio =
          std::min(double(width) / src->width, double(height) / src->height);
      int w = std::max(1, int(src->width * ratio)),
          h = std::max(1, int(src->height * ratio));
      bgra.assign(size_t(width) * height * 4, 0);
      scale = sws_getCachedContext(
          scale, src->width, src->height, AVPixelFormat(src->format), w, h,
          AV_PIX_FMT_BGRA, SWS_FAST_BILINEAR, nullptr, nullptr, nullptr);
      uint8_t *dst =
          bgra.data() + 4 * ((height - h) / 2 * width + (width - w) / 2);
      int pitch = width * 4;
      uint8_t *planes[4] = {dst};
      int pitches[4] = {pitch};
      if (color.configure(scale, true) < 0 ||
          sws_scale(scale, src->data, src->linesize, 0, src->height, planes,
                    pitches) < 0)
        return -1;
      immediate->UpdateSubresource(target, 0, nullptr, bgra.data(), pitch, 0);
    }
    return 1;
  }
};

static AVPixelFormat choose_format(AVCodecContext *ctx,
                                   const AVPixelFormat *formats) {
  if (ctx->hw_device_ctx)
    for (auto f = formats; *f != AV_PIX_FMT_NONE; ++f)
      if (*f == AV_PIX_FMT_D3D11)
        return *f;
  for (auto f = formats; *f != AV_PIX_FMT_NONE; ++f)
    if (*f == AV_PIX_FMT_YUV420P || *f == AV_PIX_FMT_YUVJ420P ||
        *f == AV_PIX_FMT_YUV420P10LE)
      return *f;
  return AV_PIX_FMT_NONE;
}

extern "C" Decoder *desk_decoder_new(int hw, HWND hwnd) {
  auto d = std::make_unique<Decoder>();
  auto *codec = avcodec_find_decoder(AV_CODEC_ID_H264);
  d->ctx = avcodec_alloc_context3(codec);
  if (!codec || !d->ready() || !d->shown)
    return nullptr;
  d->hwnd = hwnd;
  d->ctx->get_format = choose_format;
  d->ctx->thread_count = hw ? 1 : 4;
  d->ctx->thread_type = FF_THREAD_SLICE;
  d->ctx->flags |= AV_CODEC_FLAG_LOW_DELAY;
  d->ctx->max_pixels = int64_t(8192) * 8192;
  if (hw) {
    if (av_hwdevice_ctx_create(&d->ctx->hw_device_ctx, AV_HWDEVICE_TYPE_D3D11VA,
                               nullptr, nullptr, 0) < 0)
      return nullptr;
    auto *avdev =
        reinterpret_cast<AVHWDeviceContext *>(d->ctx->hw_device_ctx->data);
    d->device = static_cast<AVD3D11VADeviceContext *>(avdev->hwctx)->device;
  }
  return avcodec_open2(d->ctx, codec, nullptr) >= 0 ? d.release() : nullptr;
}
extern "C" void desk_decoder_free(Decoder *d) { delete d; }
extern "C" void desk_decoder_flush(Decoder *d) {
  avcodec_flush_buffers(d->ctx);
}
// Result: 0 buffered, 1 clean delta, 2 damaged bitstream, 3 clean key picture.
// Negative values are decoder/backend errors, including device failures.
extern "C" int desk_decode(Decoder *d, const uint8_t *bytes, int len,
                           int *width, int *height, int *hardware) {
  av_packet_unref(d->packet);
  int rc = av_new_packet(d->packet, len);
  if (rc < 0)
    return rc;
  memcpy(d->packet->data, bytes, len);
  if ((rc = avcodec_send_packet(d->ctx, d->packet)) < 0)
    return rc == AVERROR_INVALIDDATA ? 2 : rc;
  av_frame_unref(d->frame);
  rc = avcodec_receive_frame(d->ctx, d->frame);
  if (rc == AVERROR(EAGAIN))
    return 0;
  if (rc < 0)
    return rc == AVERROR_INVALIDDATA ? 2 : rc;
  // FFmpeg can return a picture with concealed slices instead of an error.
  if (d->frame->decode_error_flags || (d->frame->flags & AV_FRAME_FLAG_CORRUPT))
    return 2;
  *width = d->frame->width;
  *height = d->frame->height;
  *hardware = d->frame->format == AV_PIX_FMT_D3D11;
  return (d->frame->flags & AV_FRAME_FLAG_KEY) ? 3 : 1;
}
extern "C" void desk_decoder_bind_window(Decoder *d, HWND hwnd) { d->hwnd = hwnd; }
extern "C" int desk_present(Decoder *d) { return d->present(); }
extern "C" int desk_refresh_surface(Decoder *d) { return d->refresh_surface(); }
extern "C" void desk_test_viewport(Decoder *d, unsigned *w, unsigned *h) {
  *w = d->width;
  *h = d->height;
}
// Calibration tests sample an offscreen target drawn by the same presentation
// path as the swap chain. Normal decoding never reads back a rendered frame.
extern "C" int desk_test_render_row(Decoder *d, int w, int h, int row, uint8_t *out, int bytes) {
  if (!out || w <= 0 || h <= 0 || row < 0 || row >= h || int64_t(w) * 4 != bytes ||
      FAILED(d->graphics_device()))
    return -1;
  D3D11_TEXTURE2D_DESC desc{};
  desc.Width = w;
  desc.Height = h;
  desc.MipLevels = 1;
  desc.ArraySize = 1;
  desc.Format = DXGI_FORMAT_B8G8R8A8_UNORM;
  desc.SampleDesc.Count = 1;
  desc.Usage = D3D11_USAGE_DEFAULT;
  desc.BindFlags = D3D11_BIND_RENDER_TARGET;
  ComPtr<ID3D11Texture2D> target, staging;
  if (FAILED(d->device->CreateTexture2D(&desc, nullptr, &target)) ||
      d->render(target.Get(), w, h) < 0)
    return -1;
  desc.BindFlags = 0;
  desc.CPUAccessFlags = D3D11_CPU_ACCESS_READ;
  desc.Usage = D3D11_USAGE_STAGING;
  if (FAILED(d->device->CreateTexture2D(&desc, nullptr, &staging)))
    return -1;
  d->immediate->CopyResource(staging.Get(), target.Get());
  D3D11_MAPPED_SUBRESOURCE map{};
  if (FAILED(d->immediate->Map(staging.Get(), 0, D3D11_MAP_READ, 0, &map)))
    return -1;
  memcpy(out, static_cast<uint8_t *>(map.pData) + size_t(row) * map.RowPitch,
         bytes);
  d->immediate->Unmap(staging.Get(), 0);
  return 0;
}
// Read the displayed AVFrame, so a buffered or skipped access unit cannot change its cursor.
extern "C" int desk_frame_tag(Decoder *d, const uint8_t *uuid, uint8_t *out, size_t size) {
  for (int i = 0; i < d->frame->nb_side_data; ++i) {
    const auto *side = d->frame->side_data[i];
    if (side->type == AV_FRAME_DATA_SEI_UNREGISTERED && side->size == 16 + size &&
        std::memcmp(side->data, uuid, 16) == 0) {
      std::memcpy(out, side->data + 16, size);
      return 1;
    }
  }
  return 0;
}
// Only the optical-check viewer calls this. Normally a hardware frame stays on
// the GPU.
extern "C" int desk_luma(Decoder *d, const uint8_t **luma, int *pitch) {
  AVFrame *src = nullptr;
  if (d->cpu_frame(&src) < 0 ||
      (src->format != AV_PIX_FMT_NV12 && src->format != AV_PIX_FMT_YUV420P &&
       src->format != AV_PIX_FMT_YUVJ420P))
    return -1;
  *luma = src->data[0];
  *pitch = src->linesize[0];
  return *pitch > 0 ? 0 : -1;
}
