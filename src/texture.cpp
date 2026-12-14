#include <windows.h>
#include <d3d11_1.h>
#include <dxgi1_2.h>
#include <winrt/base.h>
#include <winrt/Windows.Foundation.h>
#include <winrt/Windows.Graphics.Capture.h>
#include <winrt/Windows.Graphics.DirectX.Direct3D11.h>
#include <windows.graphics.capture.interop.h>
#include <windows.graphics.directx.direct3d11.interop.h>
#include <chrono>
#include <windows.foundation.h>
#include <wrl.h>
#include "texture_abi.h"
#include <memory>

using namespace winrt;
using namespace winrt::Windows::Graphics::Capture;
using namespace winrt::Windows::Graphics::DirectX;
using namespace winrt::Windows::Graphics::DirectX::Direct3D11;

struct Device {
    com_ptr<ID3D11Device> gpu;
    com_ptr<ID3D11DeviceContext> ctx;
    Device() {
        check_hresult(D3D11CreateDevice(nullptr, D3D_DRIVER_TYPE_HARDWARE, nullptr,
            D3D11_CREATE_DEVICE_BGRA_SUPPORT | D3D11_CREATE_DEVICE_VIDEO_SUPPORT, nullptr, 0, D3D11_SDK_VERSION,
            gpu.put(), nullptr, ctx.put()));
    }
};

// WGC accepts a top-level window. Only move the plugin's own child HWND,
// keeping Tauri's logical window and the controller alive for input.
struct CaptureHost {
    HWND window = nullptr, child = nullptr, parent = nullptr;
    POINT position{};
    UINT width = 0, height = 0;

    void attach(HWND source) {
        if (GetWindowThreadProcessId(source, nullptr) != GetCurrentThreadId() ||
            !(GetWindowLongW(source, GWL_STYLE) & WS_CHILD)) throw hresult_invalid_argument();
        RECT bounds{};
        parent = GetParent(source);
        if (!parent || !GetClientRect(source, &bounds)) throw_last_error();
        width = bounds.right;
        height = bounds.bottom;
        if (!width || !height || width > 16384 || height > 16384) throw hresult_invalid_argument();
        MapWindowPoints(source, parent, &position, 1);
        const int left = GetSystemMetrics(SM_XVIRTUALSCREEN) - int(width) - 64;
        window = CreateWindowExW(WS_EX_NOACTIVATE | WS_EX_TOOLWINDOW, L"STATIC", L"",
            WS_POPUP | WS_CLIPCHILDREN, left, 0, width, height, nullptr, nullptr,
            GetModuleHandleW(nullptr), nullptr);
        if (!window) throw_last_error();
        if (!SetParent(source, window)) throw_last_error();
        child = source;
        if (!SetWindowPos(child, HWND_TOP, 0, 0, width, height, SWP_NOACTIVATE)) throw_last_error();
        ShowWindow(window, SW_SHOWNOACTIVATE);
    }

    ~CaptureHost() {
        if (!window) return;
        ShowWindow(window, SW_HIDE);
        if (child && GetParent(child) == window && IsWindow(parent)) {
            if (!SetParent(child, parent)) return;
            SetWindowPos(child, HWND_BOTTOM, position.x, position.y, 0, 0,
                         SWP_NOACTIVATE | SWP_NOSIZE);
        }
        DestroyWindow(window);
    }
};

// Owned and called exclusively on the receiving WebView2's STA.
struct PreviewStream {
    CaptureHost host;
    Device device;
    com_ptr<TextureStream> stream;
    Direct3D11CaptureFramePool pool{nullptr};
    GraphicsCaptureSession session{nullptr};
    EventRegistrationToken token{};
    unsigned allocated = 0;

    HRESULT failure = S_OK;
    HWND dispatcher = nullptr;
    Direct3D11CaptureFramePool::FrameArrived_revoker subscription;
    const char* stage = "environment";

    static LRESULT CALLBACK dispatch(HWND window, UINT message, WPARAM w, LPARAM l) noexcept {
        if (message != WM_APP) return DefWindowProcW(window, message, w, l);
        auto self = reinterpret_cast<PreviewStream*>(GetWindowLongPtrW(window, GWLP_USERDATA));
        if (self && SUCCEEDED(self->failure)) {
            try { self->submit(); }
            catch (...) { self->failure = to_hresult(); self->stream->Stop(); }
        }
        return 0;
    }

    void init(HWND source, IUnknown* env, LPCWSTR id, LPCWSTR origin) {
        com_ptr<TextureEnvironment> factory;
        check_hresult(env->QueryInterface(__uuidof(TextureEnvironment), factory.put_void()));
        stage = "create stream";
        check_hresult(factory->CreateTextureStream(id, device.gpu.get(), stream.put()));
        stage = "origin";
        check_hresult(stream->AddAllowedOrigin(origin, FALSE));
        stage = "offscreen host";
        host.attach(source);
        stage = "capture";
        auto capture = get_activation_factory<GraphicsCaptureItem, IGraphicsCaptureItemInterop>();
        GraphicsCaptureItem item{nullptr};
        check_hresult(capture->CreateForWindow(host.window, guid_of<GraphicsCaptureItem>(), put_abi(item)));
        com_ptr<::IInspectable> inspectable;
        check_hresult(CreateDirect3D11DeviceFromDXGIDevice(device.gpu.as<IDXGIDevice>().get(), inspectable.put()));
        pool = Direct3D11CaptureFramePool::CreateFreeThreaded(
            inspectable.as<IDirect3DDevice>(), DirectXPixelFormat::B8G8R8A8UIntNormalized, 3, item.Size());
        session = pool.CreateCaptureSession(item);
        if (auto cursor = session.try_as<IGraphicsCaptureSession2>())
            cursor.IsCursorCaptureEnabled(false);
        if (auto rate = session.try_as<IGraphicsCaptureSession5>())
            rate.MinUpdateInterval(std::chrono::milliseconds(1));
        auto handler = Microsoft::WRL::Callback<StartHandler>(
            [captureSession = session, running = false](TextureStream*, IUnknown*) mutable -> HRESULT {
                if (running) return S_OK;
                try { captureSession.StartCapture(); }
                catch (...) { return to_hresult(); }
                running = true;
                return S_OK;
            });
        check_hresult(stream->add_StartRequested(handler.Get(), &token));
        // WebView2 requires presentation on its owning STA. The capture
        // thread posts only a notification and never touches the stream.
        WNDCLASSW wc{};
        wc.lpfnWndProc = dispatch;
        wc.hInstance = GetModuleHandleW(nullptr);
        wc.lpszClassName = L"FabricTextureDispatch";
        if (!RegisterClassW(&wc) && GetLastError() != ERROR_CLASS_ALREADY_EXISTS) throw_last_error();
        dispatcher = CreateWindowExW(0, wc.lpszClassName, nullptr, 0, 0, 0, 0, 0,
            HWND_MESSAGE, nullptr, wc.hInstance, nullptr);
        if (!dispatcher) throw_last_error();
        SetWindowLongPtrW(dispatcher, GWLP_USERDATA, reinterpret_cast<LONG_PTR>(this));
        subscription = pool.FrameArrived(auto_revoke, [window = dispatcher](auto&&, auto&&) {
            PostMessageW(window, WM_APP, 0, 0);
        });

    }

    void submit() {
        auto frame = pool.TryGetNextFrame();
        if (!frame) return;
        // Skip stale frames after a delayed animation callback.
        for (int i = 0; i < 2; ++i) {
            auto recent = pool.TryGetNextFrame();
            if (!recent) break;
            frame = std::move(recent);
        }
        auto access = frame.Surface().as<::Windows::Graphics::DirectX::Direct3D11::IDirect3DDxgiInterfaceAccess>();
        com_ptr<ID3D11Texture2D> source;
        check_hresult(access->GetInterface(__uuidof(ID3D11Texture2D), source.put_void()));
        com_ptr<Texture> texture;
        stage = "available";
        auto hr = stream->GetAvailableTexture(texture.put());
        if (hr == HRESULT_FROM_WIN32(ERROR_NO_MORE_ITEMS)) {
            // A slow consumer can temporarily hold all buffers. Drop the frame.
            if (allocated >= 6) return;
            stage = "allocate";
            check_hresult(stream->CreateTexture((host.width + 1) & ~1u, (host.height + 1) & ~1u, texture.put()));
            ++allocated;
        } else check_hresult(hr);
        stage = "resource";
        com_ptr<IUnknown> resource;
        check_hresult(texture->get_Resource(resource.put()));
        auto target = resource.as<ID3D11Texture2D>();
        stage = "convert";
        convert(source.get(), target.get());
        stage = "present";
        check_hresult(stream->PresentTexture(texture.get()));
    }

    com_ptr<ID3D11VideoProcessorEnumerator> formats;
    com_ptr<ID3D11VideoProcessor> processor;

    void convert(ID3D11Texture2D* source, ID3D11Texture2D* target) {
        auto video = device.gpu.as<ID3D11VideoDevice>();
        auto context = device.ctx.as<ID3D11VideoContext>();
        if (!processor) {
            D3D11_TEXTURE2D_DESC desc{};
            source->GetDesc(&desc);
            D3D11_VIDEO_PROCESSOR_CONTENT_DESC info{};
            info.InputFrameFormat = D3D11_VIDEO_FRAME_FORMAT_PROGRESSIVE;
            info.InputWidth = desc.Width;
            info.InputHeight = desc.Height;
            info.InputFrameRate = info.OutputFrameRate = {60,1};
            target->GetDesc(&desc);
            info.OutputWidth = desc.Width;
            info.OutputHeight = desc.Height;
            check_hresult(video->CreateVideoProcessorEnumerator(&info, formats.put()));
            check_hresult(video->CreateVideoProcessor(formats.get(), 0, processor.put()));
            D3D11_VIDEO_PROCESSOR_COLOR_SPACE color{};
            color.YCbCr_Matrix = 1; // BT.709
            context->VideoProcessorSetOutputColorSpace(processor.get(), &color);
        }
        D3D11_VIDEO_PROCESSOR_OUTPUT_VIEW_DESC out{};
        out.ViewDimension = D3D11_VPOV_DIMENSION_TEXTURE2D;
        com_ptr<ID3D11VideoProcessorOutputView> output;
        check_hresult(video->CreateVideoProcessorOutputView(target, formats.get(), &out, output.put()));
        D3D11_VIDEO_PROCESSOR_INPUT_VIEW_DESC in{};
        in.ViewDimension = D3D11_VPIV_DIMENSION_TEXTURE2D;
        com_ptr<ID3D11VideoProcessorInputView> input;
        check_hresult(video->CreateVideoProcessorInputView(source, formats.get(), &in, input.put()));
        D3D11_VIDEO_PROCESSOR_STREAM v{};
        v.Enable = TRUE;
        v.pInputSurface = input.get();
        com_ptr<IDXGIKeyedMutex> mutex;
        check_hresult(target->QueryInterface(__uuidof(IDXGIKeyedMutex), mutex.put_void()));
        stage = "acquire";
        if (mutex->AcquireSync(0, 5) != S_OK) throw hresult_error(E_FAIL);
        // WebView2's NV12 surface requires key 0 on both sides.
        auto hr = context->VideoProcessorBlt(processor.get(), output.get(), 0, 1, &v);
        check_hresult(mutex->ReleaseSync(0));
        check_hresult(hr);
        device.ctx->Flush();
    }

    ~PreviewStream() {
        subscription.revoke();
        if (dispatcher) DestroyWindow(dispatcher);
        if (stream) {
            stream->remove_StartRequested(token);
            stream->Stop();
        }
        try {
            if (session) session.Close();
            if (pool) pool.Close();
        } catch (...) {}
    }
};

// Rust owns each stream on the WebView2 UI thread.
extern "C" HRESULT fabric_texture_open(HWND source, IUnknown* env, LPCWSTR id, LPCWSTR origin,
                                       PreviewStream** result, const char** stage) noexcept {
    std::unique_ptr<PreviewStream> preview;
    try {
        preview = std::make_unique<PreviewStream>();
        preview->init(source, env, id, origin);
        *result = preview.release();
        return S_OK;
    } catch (...) {
        *stage = preview ? preview->stage : "D3D11";
        return to_hresult();
    }
}

extern "C" void fabric_texture_close(PreviewStream* stream) noexcept {
    delete stream;
}
