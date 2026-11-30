// Capture only the requested lab HWND. PrintWindow misses GPU-composited GPUI
// and D3D11 child surfaces. No capture picker or desktop-wide readback is used.
#include <windows.h>
#include <d3d11.h>
#include <windows.graphics.capture.interop.h>
#include <windows.graphics.directx.direct3d11.interop.h>
#include <winrt/Windows.Foundation.h>
#include <winrt/Windows.Graphics.Capture.h>
#include <winrt/Windows.Graphics.DirectX.Direct3D11.h>
#include <chrono>
#include <cstdio>
#include <fcntl.h>
#include <io.h>
#include <thread>

using namespace winrt;
using namespace winrt::Windows::Graphics::Capture;
using namespace winrt::Windows::Graphics::DirectX;
using namespace winrt::Windows::Graphics::DirectX::Direct3D11;
using namespace std::chrono_literals;

int main(int argc, char** argv) {
    if (argc != 2) return 2;
    try {
        init_apartment(apartment_type::multi_threaded);
        auto hwnd = reinterpret_cast<HWND>(std::stoull(argv[1]));
        wchar_t title[256]{};
        GetWindowTextW(hwnd, title, ARRAYSIZE(title));
        if (std::wstring_view(title).find(L"NN远程") != 0 &&
                std::wstring_view(title).find(L"DeskStream") != 0) {
            throw std::runtime_error("Expected the window of the test client");
        }
        auto interop = get_activation_factory<GraphicsCaptureItem, IGraphicsCaptureItemInterop>();
        GraphicsCaptureItem item{nullptr};
        check_hresult(interop->CreateForWindow(hwnd, guid_of<GraphicsCaptureItem>(), put_abi(item)));
        com_ptr<ID3D11Device> native;
        com_ptr<ID3D11DeviceContext> context;
        check_hresult(D3D11CreateDevice(nullptr, D3D_DRIVER_TYPE_HARDWARE, nullptr,
            D3D11_CREATE_DEVICE_BGRA_SUPPORT, nullptr, 0, D3D11_SDK_VERSION,
            native.put(), nullptr, context.put()));
        com_ptr<IInspectable> inspectable;
        check_hresult(CreateDirect3D11DeviceFromDXGIDevice(native.as<IDXGIDevice>().get(), inspectable.put()));
        auto pool = Direct3D11CaptureFramePool::CreateFreeThreaded(
            inspectable.as<IDirect3DDevice>(), DirectXPixelFormat::B8G8R8A8UIntNormalized, 2, item.Size());
        auto session = pool.CreateCaptureSession(item);
        session.StartCapture();
        Direct3D11CaptureFrame frame{nullptr};
        auto until = std::chrono::steady_clock::now() + 4s;
        while (!frame && std::chrono::steady_clock::now() < until) {
            frame = pool.TryGetNextFrame();
            if (!frame) std::this_thread::sleep_for(10ms);
        }
        if (!frame) throw std::runtime_error("Window capture timed out");
        auto access = frame.Surface().as<::Windows::Graphics::DirectX::Direct3D11::IDirect3DDxgiInterfaceAccess>();
        com_ptr<ID3D11Texture2D> texture, staging;
        check_hresult(access->GetInterface(__uuidof(ID3D11Texture2D), texture.put_void()));
        D3D11_TEXTURE2D_DESC desc{};
        texture->GetDesc(&desc);
        desc.BindFlags = desc.MiscFlags = 0;
        desc.Usage = D3D11_USAGE_STAGING;
        desc.CPUAccessFlags = D3D11_CPU_ACCESS_READ;
        check_hresult(native->CreateTexture2D(&desc, nullptr, staging.put()));
        context->CopyResource(staging.get(), texture.get());
        D3D11_MAPPED_SUBRESOURCE mapped{};
        check_hresult(context->Map(staging.get(), 0, D3D11_MAP_READ, 0, &mapped));
        const auto size = frame.ContentSize();
        if (size.Width <= 0 || size.Height <= 0 || unsigned(size.Width) > desc.Width ||
                unsigned(size.Height) > desc.Height) {
            throw std::runtime_error("The window was resized during capture");
        }
        _setmode(_fileno(stdout), _O_BINARY);
        const uint32_t header[] = {uint32_t(size.Width), uint32_t(size.Height)};
        fwrite(header, sizeof(header), 1, stdout);
        for (int row = 0; row < size.Height; ++row) {
            auto pixels = static_cast<const uint8_t*>(mapped.pData) + size_t(row) * mapped.RowPitch;
            if (fwrite(pixels, 4, size.Width, stdout) != size_t(size.Width)) return 1;
        }
        context->Unmap(staging.get(), 0);
        return 0;
    } catch (const hresult_error& e) {
        fwprintf(stderr, L"Window capture failed: %ls\n", e.message().c_str());
    } catch (const std::exception& e) {
        fprintf(stderr, "Window capture failed: %s\n", e.what());
    }
    return 1;
}
