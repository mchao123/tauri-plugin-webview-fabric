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
#include <atomic>
#include <utility>

using namespace winrt;
using namespace winrt::Windows::Graphics::Capture;
using namespace winrt::Windows::Graphics::DirectX;
using namespace winrt::Windows::Graphics::DirectX::Direct3D11;

struct Device {
    com_ptr<ID3D11Device> gpu;
    com_ptr<ID3D11DeviceContext> ctx;
    IDirect3DDevice capture{nullptr};
    Device() {
        check_hresult(D3D11CreateDevice(nullptr, D3D_DRIVER_TYPE_HARDWARE, nullptr,
            D3D11_CREATE_DEVICE_BGRA_SUPPORT | D3D11_CREATE_DEVICE_VIDEO_SUPPORT, nullptr, 0, D3D11_SDK_VERSION,
            gpu.put(), nullptr, ctx.put()));
        com_ptr<::IInspectable> inspectable;
        check_hresult(CreateDirect3D11DeviceFromDXGIDevice(gpu.as<IDXGIDevice>().get(), inspectable.put()));
        capture = inspectable.as<IDirect3DDevice>();
    }

    // The immediate context stays on one WebView2 STA. Only live streams own it.
    static std::shared_ptr<Device> acquire() {
        static thread_local std::weak_ptr<Device> cached;
        auto device = cached.lock();
        if (!device || FAILED(device->gpu->GetDeviceRemovedReason())) {
            device = std::make_shared<Device>();
            cached = device;
        }
        return device;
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
        position = {};
        MapWindowPoints(source, parent, &position, 1);
        const int left = GetSystemMetrics(SM_XVIRTUALSCREEN) - int(width) - 64;
        window = CreateWindowExW(WS_EX_NOACTIVATE | WS_EX_TOOLWINDOW, L"STATIC", L"",
            WS_POPUP | WS_CLIPCHILDREN, left, 0, width, height, nullptr, nullptr,
            GetModuleHandleW(nullptr), nullptr);
        if (!window) throw_last_error();
        if (!SetParent(source, window)) throw_last_error();
        child = source;
        if (GetAncestor(child, GA_ROOT) != window) throw hresult_error(E_UNEXPECTED);
        if (!SetWindowPos(child, HWND_TOP, 0, 0, width, height, SWP_NOACTIVATE)) throw_last_error();
        ShowWindow(window, SW_SHOWNOACTIVATE);
    }

    void restore() {
        if (!window) return;
        ShowWindow(window, SW_HIDE);
        if (child && GetParent(child) == window && IsWindow(parent)) {
            if (!SetParent(child, parent)) throw_last_error();
            SetWindowPos(child, HWND_BOTTOM, position.x, position.y, 0, 0,
                         SWP_NOACTIVATE | SWP_NOSIZE);
        }
        DestroyWindow(window);
        window = nullptr;
    }

    ~CaptureHost() {
        try { restore(); } catch (...) {}
    }
};

// Owned and called exclusively on the receiving WebView2's STA.
struct PreviewStream {
    CaptureHost host;
    const std::shared_ptr<Device> device = Device::acquire();
    com_ptr<TextureStream> stream;
    Direct3D11CaptureFramePool pool{nullptr};
    GraphicsCaptureSession session{nullptr};
    EventRegistrationToken token{};
    static constexpr int captureFrames = 1;
    static constexpr unsigned maxOutputs = 3;
    static constexpr UINT trimDelayMs = 500;
    static constexpr UINT_PTR refreshTimer = 2;
    ULONGLONG refreshAfter = 0;
    unsigned allocated = 0;
    ULONGLONG lastPresent = 0;
    bool trimScheduled = false;

    HWND child = nullptr;
    bool native = false, started = false;
    com_ptr<ID3D11Texture2D> snapshot;
    HRESULT failure = S_OK;
    HWND dispatcher = nullptr;
    std::shared_ptr<std::atomic_bool> pending = std::make_shared<std::atomic_bool>(false);
    Direct3D11CaptureFramePool::FrameArrived_revoker subscription;
    const char* stage = "environment";

    static LRESULT CALLBACK dispatch(HWND window, UINT message, WPARAM w, LPARAM l) noexcept {
        if (message != WM_APP && message != WM_APP + 1 && message != WM_TIMER)
            return DefWindowProcW(window, message, w, l);
        auto self = reinterpret_cast<PreviewStream*>(GetWindowLongPtrW(window, GWLP_USERDATA));
        if (self && SUCCEEDED(self->failure)) {
            if (message == WM_TIMER && w == 1) {
                if (GetTickCount64() - self->lastPresent >= trimDelayMs) {
                    KillTimer(window, 1);
                    self->trimScheduled = false;
                    self->trimOutputs(1);
                }
                return 0;
            }
            if (message == WM_APP) self->pending->store(false);
            try {
                if (message == WM_TIMER && w == refreshTimer) {
                    KillTimer(window, refreshTimer);
                    if (self->pool && self->refreshAfter && self->lastPresent < self->refreshAfter) {
                        self->closeCapture();
                        self->startCapture();
                    }
                } else if (message == WM_APP + 1 && !self->started) {
                    self->started = true;
                    if (self->session) self->session.StartCapture();
                } else if (message == WM_APP && self->pool) self->submit();
            }
            catch (...) { self->failure = to_hresult(); self->stream->Stop(); }
        }
        return 0;
    }

    void init(HWND source, IUnknown* env, LPCWSTR id, LPCWSTR origin, bool initialNative) {
        com_ptr<TextureEnvironment> factory;
        check_hresult(env->QueryInterface(__uuidof(TextureEnvironment), factory.put_void()));
        stage = "create stream";
        check_hresult(factory->CreateTextureStream(id, device->gpu.get(), stream.put()));
        stage = "origin";
        check_hresult(stream->AddAllowedOrigin(origin, FALSE));
        child = source;
        if (!(GetWindowLongW(child, GWL_STYLE) & WS_CHILD))
            throw hresult_invalid_argument();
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
        switchCapture(initialNative);
        auto handler = Microsoft::WRL::Callback<StartHandler>(
            [window = dispatcher](TextureStream*, IUnknown*) -> HRESULT {
                return PostMessageW(window, WM_APP + 1, 0, 0) ? S_OK : E_FAIL;
            });
        check_hresult(stream->add_StartRequested(handler.Get(), &token));
    }

    void closeCapture() {
        if (dispatcher) KillTimer(dispatcher, refreshTimer);
        refreshAfter = 0;
        subscription.revoke();
        auto oldSession = std::exchange(session, nullptr);
        auto oldPool = std::exchange(pool, nullptr);
        if (oldSession) oldSession.Close();
        if (oldPool) oldPool.Close();
        pending->store(false);
    }

    void switchCapture(bool useNative) {
        check_hresult(failure);
        if (!useNative && session && !native && GetParent(child) == host.window) return;
        closeCapture();
        stage = "switch capture host";
        native = useNative;
        snapshot = nullptr;
        processor = nullptr;
        formats = nullptr;
        if (native) {
            host.restore();
            return;
        }
        host.attach(child);
        startCapture();
    }

    void startCapture() {
        stage = "capture";
        auto capture = get_activation_factory<GraphicsCaptureItem, IGraphicsCaptureItemInterop>();
        GraphicsCaptureItem item{nullptr};
        check_hresult(capture->CreateForWindow(host.window,
            guid_of<GraphicsCaptureItem>(), put_abi(item)));
        pool = Direct3D11CaptureFramePool::CreateFreeThreaded(
            device->capture, DirectXPixelFormat::B8G8R8A8UIntNormalized, captureFrames, item.Size());
        session = pool.CreateCaptureSession(item);
        if (auto cursor = session.try_as<IGraphicsCaptureSession2>())
            cursor.IsCursorCaptureEnabled(false);
        if (auto rate = session.try_as<IGraphicsCaptureSession5>())
            rate.MinUpdateInterval(std::chrono::milliseconds(1));
        // Coalesce notifications until the STA consumes the single capture buffer.
        subscription = pool.FrameArrived(auto_revoke, [window = dispatcher, queued = pending](auto&&, auto&&) {
            if (!queued->exchange(true) && !PostMessageW(window, WM_APP, 0, 0))
                queued->store(false);
        });
        if (started) session.StartCapture();
    }

    void resize() {
        check_hresult(failure);
        if (native || !host.window || GetAncestor(child, GA_ROOT) != host.window)
            throw hresult_error(E_UNEXPECTED);
        RECT bounds{};
        if (!GetClientRect(host.child, &bounds)) throw_last_error();
        const int w = bounds.right, h = bounds.bottom;
        if (w <= 0 || h <= 0 || w > 16384 || h > 16384) throw hresult_invalid_argument();
        if (host.width == UINT(w) && host.height == UINT(h)) return;
        const int left = GetSystemMetrics(SM_XVIRTUALSCREEN) - w - 64;
        if (!SetWindowPos(host.window, nullptr, left, 0, w, h, SWP_NOACTIVATE | SWP_NOZORDER))
            throw_last_error();
        trimOutputs(0);
        pool.Recreate(device->capture, DirectXPixelFormat::B8G8R8A8UIntNormalized, captureFrames, {w, h});
        host.width = w;
        host.height = h;
        // The only buffer can still hold a pre-layout frame when the page
        // settles. Request a fresh capture once if updates stop after resize.
        refreshAfter = GetTickCount64() + 80;
        SetTimer(dispatcher, refreshTimer, 120, nullptr);
        processor = nullptr;
        formats = nullptr;
    }

    // The JPEG decoder runs on a worker. Only the STA uploads and presents.
    void upload(const BYTE* pixels, UINT w, UINT h) {
        if (!native || !started) return;
        check_hresult(failure);
        RECT bounds{};
        if (!GetClientRect(child, &bounds) || bounds.right != int(w) || bounds.bottom != int(h)) return;
        if (!snapshot || host.width != w || host.height != h) {
            snapshot = nullptr;
            processor = nullptr;
            formats = nullptr;
            D3D11_TEXTURE2D_DESC desc{};
            desc.Width = w;
            desc.Height = h;
            desc.MipLevels = desc.ArraySize = desc.SampleDesc.Count = 1;
            desc.Format = DXGI_FORMAT_B8G8R8A8_UNORM;
            desc.BindFlags = D3D11_BIND_RENDER_TARGET | D3D11_BIND_SHADER_RESOURCE;
            check_hresult(device->gpu->CreateTexture2D(&desc, nullptr, snapshot.put()));
            host.width = w;
            host.height = h;
        }
        device->ctx->UpdateSubresource(snapshot.get(), 0, nullptr, pixels, w * 4, 0);
        present(snapshot.get());
    }

    void submit() {
        auto frame = pool.TryGetNextFrame();
        if (!frame) return;
        auto size = frame.ContentSize();
        if (size.Width != int(host.width) || size.Height != int(host.height)) return;
        auto access = frame.Surface().as<::Windows::Graphics::DirectX::Direct3D11::IDirect3DDxgiInterfaceAccess>();
        com_ptr<ID3D11Texture2D> source;
        check_hresult(access->GetInterface(__uuidof(ID3D11Texture2D), source.put_void()));
        present(source.get());
    }

    // Never wait for the browser or retire a surface it is still displaying.
    void trimOutputs(unsigned keep) noexcept {
        while (allocated > keep) {
            com_ptr<Texture> spare;
            if (stream->GetAvailableTexture(spare.put()) != S_OK || !spare) break;
            if (FAILED(stream->CloseTexture(spare.get()))) break;
            --allocated;
        }
    }

    void present(ID3D11Texture2D* source) {
        const UINT width = (host.width + 1) & ~1u, height = (host.height + 1) & ~1u;
        com_ptr<Texture> texture;
        com_ptr<ID3D11Texture2D> target;
        // Retire old buffers only once the browser has returned them.
        const unsigned maxRetirements = allocated;
        for (unsigned retired = 0; ; ++retired) {
            stage = "available";
            auto hr = stream->GetAvailableTexture(texture.put());
            if (hr == HRESULT_FROM_WIN32(ERROR_NO_MORE_ITEMS)) {
                // A slow consumer can temporarily hold all buffers. Drop the frame.
                if (allocated >= maxOutputs) return;
                stage = "allocate";
                check_hresult(stream->CreateTexture(width, height, texture.put()));
                ++allocated;
            } else check_hresult(hr);
            stage = "resource";
            com_ptr<IUnknown> resource;
            check_hresult(texture->get_Resource(resource.put()));
            target = resource.as<ID3D11Texture2D>();
            D3D11_TEXTURE2D_DESC desc{};
            target->GetDesc(&desc);
            if (desc.Width == width && desc.Height == height) break;
            if (retired >= maxRetirements || !allocated) throw hresult_error(E_UNEXPECTED);
            check_hresult(stream->CloseTexture(texture.get()));
            texture = nullptr;
            --allocated;
        }
        stage = "convert";
        convert(source, target.get());
        stage = "present";
        check_hresult(stream->PresentTexture(texture.get()));
        lastPresent = GetTickCount64();
        if (allocated > 1 && !trimScheduled)
            trimScheduled = SetTimer(dispatcher, 1, trimDelayMs, nullptr) != 0;
    }

    com_ptr<ID3D11VideoProcessorEnumerator> formats;
    com_ptr<ID3D11VideoProcessor> processor;

    void convert(ID3D11Texture2D* source, ID3D11Texture2D* target) {
        auto video = device->gpu.as<ID3D11VideoDevice>();
        auto context = device->ctx.as<ID3D11VideoContext>();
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
        stage = "input";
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
        device->ctx->Flush();
    }

    ~PreviewStream() {
        try { closeCapture(); } catch (...) {}
        if (dispatcher) {
            if (trimScheduled) KillTimer(dispatcher, 1);
            DestroyWindow(dispatcher);
        }
        if (stream) {
            stream->remove_StartRequested(token);
            stream->Stop();
        }
    }
};

// Rust owns each stream on the WebView2 UI thread.
extern "C" HRESULT fabric_texture_open(HWND source, IUnknown* env, LPCWSTR id, LPCWSTR origin,
                                       int native, PreviewStream** result, const char** stage) noexcept {
    std::unique_ptr<PreviewStream> preview;
    try {
        preview = std::make_unique<PreviewStream>();
        preview->init(source, env, id, origin, native != 0);
        *result = preview.release();
        return S_OK;
    } catch (...) {
        *stage = preview ? preview->stage : "D3D11";
        return to_hresult();
    }
}

extern "C" HRESULT fabric_texture_update(PreviewStream* stream, int mode) noexcept {
    try {
        if (mode == 2) stream->resize();
        else stream->switchCapture(mode == 1);
        return S_OK;
    } catch (...) { return to_hresult(); }
}

extern "C" HRESULT fabric_texture_upload(PreviewStream* stream, const BYTE* pixels, UINT w, UINT h) noexcept {
    try {
        stream->upload(pixels, w, h);
        return S_OK;
    } catch (...) {
        stream->failure = to_hresult();
        stream->stream->Stop();
        return stream->failure;
    }
}

extern "C" void fabric_texture_close(PreviewStream* stream) noexcept {
    delete stream;
}
