#pragma once
#include <algorithm>
#include <cstdint>
#include <d3d10_1.h>
#include <d3d11_1.h>
#include <dxgi1_4.h>
#include <memory>
#include <vector>
#include <wrl/client.h>
extern "C" {
#include <libavcodec/avcodec.h>
#include <libavutil/hwcontext_d3d11va.h>
#include <libavutil/opt.h>
#include <libswscale/swscale.h>
}
using Microsoft::WRL::ComPtr;

// Windows desktop RGB uses the full SDR range. The H.264 stream carries its own
// matrix/range; unspecified older DeskStream streams used the BT.601 defaults.
struct SdrYuv {
  int matrix = SWS_CS_ITU709;
  bool full = false;
  static SdrYuv from_frame(const AVFrame *frame) {
    const bool full = frame->color_range == AVCOL_RANGE_JPEG ||
                      frame->format == AV_PIX_FMT_YUVJ420P;
    int matrix = SWS_CS_ITU601;
    if (frame->colorspace == AVCOL_SPC_BT709)
      matrix = SWS_CS_ITU709;
    else if (frame->colorspace == AVCOL_SPC_BT2020_NCL)
      matrix = SWS_CS_BT2020;
    return {matrix, full};
  }
  int configure(SwsContext *scale, bool to_rgb) const {
    const int *coeff = sws_getCoefficients(matrix);
    return scale ? sws_setColorspaceDetails(scale, coeff, to_rgb ? full : 1,
                                            coeff, to_rgb ? 1 : full, 0,
                                            1 << 16, 1 << 16)
                 : -1;
  }
  DXGI_COLOR_SPACE_TYPE dxgi() const {
    if (matrix == SWS_CS_ITU709)
      return full ? DXGI_COLOR_SPACE_YCBCR_FULL_G22_LEFT_P709
                  : DXGI_COLOR_SPACE_YCBCR_STUDIO_G22_LEFT_P709;
    if (matrix == SWS_CS_BT2020)
      return full ? DXGI_COLOR_SPACE_YCBCR_FULL_G22_LEFT_P2020
                  : DXGI_COLOR_SPACE_YCBCR_STUDIO_G22_LEFT_P2020;
    return full ? DXGI_COLOR_SPACE_YCBCR_FULL_G22_LEFT_P601
                : DXGI_COLOR_SPACE_YCBCR_STUDIO_G22_LEFT_P601;
  }
};

// Reused by capture scaling and presentation. Each instance belongs to one
// media thread.
class VideoBlit {
  ComPtr<ID3D11VideoDevice> video;
  ComPtr<ID3D11VideoContext> context;
  ComPtr<ID3D11VideoContext1> context1;
  ComPtr<ID3D11VideoProcessorEnumerator> enumerator;
  ComPtr<ID3D11VideoProcessor> processor;
  UINT input_w = 0, input_h = 0, output_w = 0, output_h = 0;

public:
  HRESULT draw(ID3D11Texture2D *input, UINT slice, UINT w, UINT h,
               ID3D11Texture2D *output, UINT out_slice, bool to_rgb,
               SdrYuv yuv, UINT content_w = 0, UINT content_h = 0) {
    D3D11_TEXTURE2D_DESC spec{};
    output->GetDesc(&spec);
    if (!processor || input_w != w || input_h != h || output_w != spec.Width ||
        output_h != spec.Height) {
      ComPtr<ID3D11Device> device;
      ComPtr<ID3D11DeviceContext> immediate;
      output->GetDevice(&device);
      device->GetImmediateContext(&immediate);
      HRESULT hr = device.As(&video);
      if (FAILED(hr) || FAILED(hr = immediate.As(&context)))
        return hr;
      immediate.As(&context1);
      D3D11_VIDEO_PROCESSOR_CONTENT_DESC content{};
      content.InputFrameFormat = D3D11_VIDEO_FRAME_FORMAT_PROGRESSIVE;
      content.InputWidth = w;
      content.InputHeight = h;
      content.InputFrameRate = {60, 1};
      content.OutputWidth = spec.Width;
      content.OutputHeight = spec.Height;
      content.OutputFrameRate = {60, 1};
      content.Usage = D3D11_VIDEO_USAGE_PLAYBACK_NORMAL;
      if (FAILED(hr = video->CreateVideoProcessorEnumerator(
                     &content, enumerator.ReleaseAndGetAddressOf())) ||
          FAILED(hr = video->CreateVideoProcessor(
                     enumerator.Get(), 0, processor.ReleaseAndGetAddressOf())))
        return hr;
      input_w = w;
      input_h = h;
      output_w = spec.Width;
      output_h = spec.Height;
    }
    D3D11_VIDEO_PROCESSOR_INPUT_VIEW_DESC in{};
    in.ViewDimension = D3D11_VPIV_DIMENSION_TEXTURE2D;
    in.Texture2D.ArraySlice = slice;
    ComPtr<ID3D11VideoProcessorInputView> iv;
    HRESULT hr =
        video->CreateVideoProcessorInputView(input, enumerator.Get(), &in, &iv);
    if (FAILED(hr))
      return hr;
    D3D11_VIDEO_PROCESSOR_OUTPUT_VIEW_DESC out{};
    if (spec.ArraySize > 1) {
      out.ViewDimension = D3D11_VPOV_DIMENSION_TEXTURE2DARRAY;
      out.Texture2DArray.FirstArraySlice = out_slice;
      out.Texture2DArray.ArraySize = 1;
    } else
      out.ViewDimension = D3D11_VPOV_DIMENSION_TEXTURE2D;
    ComPtr<ID3D11VideoProcessorOutputView> ov;
    if (FAILED(hr = video->CreateVideoProcessorOutputView(
                   output, enumerator.Get(), &out, &ov)))
      return hr;
    RECT src = {0, 0, LONG(w), LONG(h)},
         dst = {0, 0, LONG(spec.Width), LONG(spec.Height)};
    // QSV's NV12 allocation is macroblock-aligned. Paint the coded rectangle,
    // leaving padding black instead of stretching 1080 lines into 1088.
    if (!to_rgb && content_w && content_h) {
      dst.right = LONG(content_w);
      dst.bottom = LONG(content_h);
    }
    if (to_rgb) {
      double ratio = std::min(double(spec.Width) / w, double(spec.Height) / h);
      LONG dw = LONG(w * ratio), dh = LONG(h * ratio);
      dst.left = (spec.Width - dw) / 2;
      dst.top = (spec.Height - dh) / 2;
      dst.right = dst.left + dw;
      dst.bottom = dst.top + dh;
    }
    D3D11_VIDEO_COLOR black{};
    black.RGBA.A = 1.f;
    context->VideoProcessorSetOutputBackgroundColor(processor.Get(), FALSE,
                                                    &black);
    context->VideoProcessorSetStreamFrameFormat(
        processor.Get(), 0, D3D11_VIDEO_FRAME_FORMAT_PROGRESSIVE);
    context->VideoProcessorSetStreamSourceRect(processor.Get(), 0, TRUE, &src);
    context->VideoProcessorSetStreamDestRect(processor.Get(), 0, TRUE, &dst);
    context->VideoProcessorSetStreamAutoProcessingMode(processor.Get(), 0,
                                                       FALSE);
    if (context1) {
      const auto rgb = DXGI_COLOR_SPACE_RGB_FULL_G22_NONE_P709;
      context1->VideoProcessorSetStreamColorSpace1(processor.Get(), 0,
                                                   to_rgb ? yuv.dxgi() : rgb);
      context1->VideoProcessorSetOutputColorSpace1(processor.Get(),
                                                   to_rgb ? rgb : yuv.dxgi());
    } else {
      if (yuv.matrix == SWS_CS_BT2020)
        return E_NOTIMPL;
      D3D11_VIDEO_PROCESSOR_COLOR_SPACE rgb{}, video_color{};
      rgb.Nominal_Range = D3D11_VIDEO_PROCESSOR_NOMINAL_RANGE_0_255;
      video_color.YCbCr_Matrix = yuv.matrix == SWS_CS_ITU709;
      video_color.Nominal_Range =
          yuv.full ? D3D11_VIDEO_PROCESSOR_NOMINAL_RANGE_0_255
                   : D3D11_VIDEO_PROCESSOR_NOMINAL_RANGE_16_235;
      context->VideoProcessorSetStreamColorSpace(processor.Get(), 0,
                                                 to_rgb ? &video_color : &rgb);
      context->VideoProcessorSetOutputColorSpace(processor.Get(),
                                                 to_rgb ? &rgb : &video_color);
    }
    D3D11_VIDEO_PROCESSOR_STREAM stream{};
    stream.Enable = TRUE;
    stream.pInputSurface = iv.Get();
    return context->VideoProcessorBlt(processor.Get(), ov.Get(), 0, 1, &stream);
  }
};

struct MediaCodec {
  AVCodecContext *ctx = nullptr;
  AVFrame *frame = av_frame_alloc();
  AVFrame *transfer = av_frame_alloc();
  AVPacket *packet = av_packet_alloc();
  SwsContext *scale = nullptr;
  VideoBlit blit;
  ~MediaCodec() {
    avcodec_free_context(&ctx);
    av_frame_free(&frame);
    av_frame_free(&transfer);
    av_packet_free(&packet);
    sws_freeContext(scale);
  }
  bool ready() const { return ctx && frame && transfer && packet; }
};
