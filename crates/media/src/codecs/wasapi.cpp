#include <algorithm>
#include <audioclient.h>
#include <memory>
#include <mmdeviceapi.h>
#include <vector>
#include <windows.h>
#include <wrl/client.h>
using Microsoft::WRL::ComPtr;

// Endpoint objects and COM apartment lifetime are confined to one audio thread.
struct Endpoint {
  ComPtr<IMMDeviceEnumerator> devices;
  ComPtr<IMMDevice> device;
  ComPtr<IAudioClient> client;
  ComPtr<IAudioCaptureClient> capture;
  ComPtr<IAudioRenderClient> render;
  bool apartment = false, started = false;
  UINT32 channels = 0, capacity = 0;
  std::vector<short> packet;
  ~Endpoint() {
    if (started)
      client->Stop();
    capture.Reset();
    render.Reset();
    client.Reset();
    device.Reset();
    devices.Reset();
    if (apartment)
      CoUninitialize();
  }
};

extern "C" Endpoint *desk_audio_new(int capture, const wchar_t *endpoint,
                                    int rate, int channels, int *error) {
  auto e = std::make_unique<Endpoint>();
  HRESULT hr = CoInitializeEx(nullptr, COINIT_MULTITHREADED);
  if (FAILED(hr) && hr != RPC_E_CHANGED_MODE) {
    *error = hr;
    return nullptr;
  }
  e->apartment = SUCCEEDED(hr);
  hr = CoCreateInstance(__uuidof(MMDeviceEnumerator), nullptr,
                        CLSCTX_INPROC_SERVER, IID_PPV_ARGS(&e->devices));
  if (SUCCEEDED(hr))
    hr = endpoint ? e->devices->GetDevice(endpoint, &e->device)
                  : e->devices->GetDefaultAudioEndpoint(eRender, eConsole,
                                                        &e->device);
  if (SUCCEEDED(hr))
    hr = e->device->Activate(__uuidof(IAudioClient), CLSCTX_INPROC_SERVER,
                             nullptr, &e->client);
  WAVEFORMATEX fmt{};
  fmt.wFormatTag = WAVE_FORMAT_PCM;
  fmt.nChannels = WORD(channels);
  fmt.nSamplesPerSec = rate;
  fmt.wBitsPerSample = 16;
  fmt.nBlockAlign = WORD(channels * 2);
  fmt.nAvgBytesPerSec = rate * fmt.nBlockAlign;
  DWORD flags = AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM |
                AUDCLNT_STREAMFLAGS_SRC_DEFAULT_QUALITY;
  if (capture)
    flags |= AUDCLNT_STREAMFLAGS_LOOPBACK;
  if (SUCCEEDED(hr))
    hr = e->client->Initialize(AUDCLNT_SHAREMODE_SHARED, flags, 400000, 0, &fmt,
                               nullptr);
  if (SUCCEEDED(hr))
    hr = e->client->GetBufferSize(&e->capacity);
  if (SUCCEEDED(hr))
    hr = capture ? e->client->GetService(IID_PPV_ARGS(&e->capture))
                 : e->client->GetService(IID_PPV_ARGS(&e->render));
  if (SUCCEEDED(hr))
    hr = e->client->Start();
  *error = hr;
  if (FAILED(hr))
    return nullptr;
  e->channels = channels;
  e->started = true;
  return e.release();
}
extern "C" void desk_audio_free(Endpoint *e) { delete e; }
extern "C" int desk_audio_read(Endpoint *e, const short **samples, int *count) {
  UINT32 frames = 0;
  HRESULT hr = e->capture->GetNextPacketSize(&frames);
  if (FAILED(hr) || !frames)
    return hr;
  BYTE *data = nullptr;
  DWORD flags = 0;
  hr = e->capture->GetBuffer(&data, &frames, &flags, nullptr, nullptr);
  if (FAILED(hr))
    return hr;
  e->packet.resize(size_t(frames) * e->channels);
  if (flags & AUDCLNT_BUFFERFLAGS_SILENT)
    std::fill(e->packet.begin(), e->packet.end(), 0);
  else
    memcpy(e->packet.data(), data, e->packet.size() * sizeof(short));
  hr = e->capture->ReleaseBuffer(frames);
  if (FAILED(hr))
    return hr;
  *samples = e->packet.data();
  *count = int(e->packet.size());
  return 1;
}
extern "C" int desk_audio_write(Endpoint *e, const short *pcm, int count) {
  UINT32 queued = 0;
  HRESULT hr = e->client->GetCurrentPadding(&queued);
  if (FAILED(hr))
    return hr;
  UINT32 frames = std::min(UINT32(count / e->channels), e->capacity - queued);
  if (!frames)
    return 0;
  BYTE *dst = nullptr;
  hr = e->render->GetBuffer(frames, &dst);
  if (FAILED(hr))
    return hr;
  memcpy(dst, pcm, frames * e->channels * sizeof(short));
  hr = e->render->ReleaseBuffer(frames, 0);
  return FAILED(hr) ? hr : int(frames * e->channels);
}
