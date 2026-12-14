// COM ABI used by WebView2 1.0.4392-prerelease. Keep vtable order and
// interface IDs together. QueryInterface gates use on other runtimes.
#pragma once
struct TextureStream;
struct __declspec(uuid("96c27a45-f142-4873-80ad-9d0cd899b2b9")) TextureEnvironment : IUnknown {
    virtual HRESULT STDMETHODCALLTYPE CreateTextureStream(LPCWSTR, IUnknown*, TextureStream**) = 0;
};
struct __declspec(uuid("0836f09c-34bd-47bf-914a-99fb56ae2d07")) Texture : IUnknown {
    virtual HRESULT STDMETHODCALLTYPE get_Handle(HANDLE*) = 0;
    virtual HRESULT STDMETHODCALLTYPE get_Resource(IUnknown**) = 0;
};
struct __declspec(uuid("62d09330-00a9-41bf-a9ae-55aaef8b3c44")) StartHandler : IUnknown {
    virtual HRESULT STDMETHODCALLTYPE Invoke(TextureStream*, IUnknown*) = 0;
};
struct __declspec(uuid("afca8431-633f-4528-abfe-7fc3bedd8962")) TextureStream : IUnknown {
    virtual HRESULT STDMETHODCALLTYPE get_Id(LPWSTR*) = 0;
    virtual HRESULT STDMETHODCALLTYPE AddAllowedOrigin(LPCWSTR, BOOL) = 0;
    virtual HRESULT STDMETHODCALLTYPE RemoveAllowedOrigin(LPCWSTR) = 0;
    virtual HRESULT STDMETHODCALLTYPE add_StartRequested(StartHandler*, EventRegistrationToken*) = 0;
    virtual HRESULT STDMETHODCALLTYPE remove_StartRequested(EventRegistrationToken) = 0;
    virtual HRESULT STDMETHODCALLTYPE add_Stopped(IUnknown*, EventRegistrationToken*) = 0;
    virtual HRESULT STDMETHODCALLTYPE remove_Stopped(EventRegistrationToken) = 0;
    virtual HRESULT STDMETHODCALLTYPE CreateTexture(UINT32, UINT32, Texture**) = 0;
    virtual HRESULT STDMETHODCALLTYPE GetAvailableTexture(Texture**) = 0;
    virtual HRESULT STDMETHODCALLTYPE CloseTexture(Texture*) = 0;
    virtual HRESULT STDMETHODCALLTYPE PresentTexture(Texture*) = 0;
    virtual HRESULT STDMETHODCALLTYPE Stop() = 0;
};
