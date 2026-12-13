// Small, dependency-free (no CRT) test: a visible window and a hardware D3D11 clear/present.
#define WIN32_LEAN_AND_MEAN
#define COBJMACROS
#include <windows.h>
#include <d3d11.h>

static const WCHAR window_class[] = L"CostaLivre2PcCheck";
static const WCHAR gpu_file[] = L"pc-check-gpu.txt";

static LRESULT CALLBACK events(HWND window, UINT msg, WPARAM w, LPARAM l) {
    if (msg == WM_CLOSE) { DestroyWindow(window); return 0; }
    return DefWindowProcW(window, msg, w, l);
}

static void report_gpu(ID3D11Device *device, D3D_FEATURE_LEVEL level) {
    static const GUID dxgi_device = {0x54ec77fa, 0x1377, 0x44e6, {0x8c, 0x32, 0x88, 0xfd, 0x5f, 0x44, 0xc8, 0x4c}};
    WCHAR path[MAX_PATH];
    DWORD size = GetModuleFileNameW(NULL, path, MAX_PATH);
    if (!size || size >= MAX_PATH) return;
    while (size && path[size - 1] != L'\\') --size;
    if (!size || size + ARRAYSIZE(gpu_file) > MAX_PATH) return;
    for (DWORD i = 0; i < ARRAYSIZE(gpu_file); ++i) path[size + i] = gpu_file[i];
    IDXGIDevice *dxgi = 0;
    if (FAILED(ID3D11Device_QueryInterface(device, &dxgi_device, (void **)&dxgi))) return;
    IDXGIAdapter *adapter = 0;
    if (SUCCEEDED(IDXGIDevice_GetAdapter(dxgi, &adapter))) {
        DXGI_ADAPTER_DESC desc;
        if (SUCCEEDED(IDXGIAdapter_GetDesc(adapter, &desc))) {
            HANDLE file = CreateFileW(path, GENERIC_WRITE, 0, NULL, CREATE_NEW, FILE_ATTRIBUTE_NORMAL, NULL);
            if (file != INVALID_HANDLE_VALUE) {
                DWORD written;
                DWORD len = 0;
                while (len < ARRAYSIZE(desc.Description) && desc.Description[len]) ++len;
                WriteFile(file, &level, sizeof(level), &written, NULL);
                WriteFile(file, desc.Description, len * sizeof(WCHAR), &written, NULL);
                CloseHandle(file);
            }
        }
        IDXGIAdapter_Release(adapter);
    }
    IDXGIDevice_Release(dxgi);
}

void pc_check_entry(void) {
    HINSTANCE instance = GetModuleHandleW(NULL);
    WNDCLASSW klass = {0};
    klass.lpfnWndProc = events;
    klass.hInstance = instance;
    klass.lpszClassName = window_class;
    if (!RegisterClassW(&klass)) ExitProcess(10);
    HWND window = CreateWindowExW(0, window_class, L"Costa Livre 2 | Teste de video",
        WS_OVERLAPPEDWINDOW | WS_VISIBLE, CW_USEDEFAULT, CW_USEDEFAULT, 620, 340,
        NULL, NULL, instance, NULL);
    if (!window) ExitProcess(10);
    DXGI_SWAP_CHAIN_DESC desc = {0};
    desc.BufferDesc.Format = DXGI_FORMAT_R8G8B8A8_UNORM;
    desc.SampleDesc.Count = 1;
    desc.BufferCount = 1;
    desc.BufferUsage = DXGI_USAGE_RENDER_TARGET_OUTPUT;
    desc.OutputWindow = window;
    desc.Windowed = TRUE;
    static const D3D_FEATURE_LEVEL levels[] = {D3D_FEATURE_LEVEL_11_1, D3D_FEATURE_LEVEL_11_0, D3D_FEATURE_LEVEL_10_1, D3D_FEATURE_LEVEL_10_0};
    D3D_FEATURE_LEVEL level;
    IDXGISwapChain *swap = 0;
    ID3D11Device *device = 0;
    ID3D11DeviceContext *ctx = 0;
    HRESULT created = D3D11CreateDeviceAndSwapChain(NULL, D3D_DRIVER_TYPE_HARDWARE, NULL, 0,
        levels, ARRAYSIZE(levels), D3D11_SDK_VERSION, &desc, &swap, &device, &level, &ctx);
    // Older D3D11 runtimes reject an explicit 11_1 request with E_INVALIDARG.
    if (created == E_INVALIDARG) {
        created = D3D11CreateDeviceAndSwapChain(NULL, D3D_DRIVER_TYPE_HARDWARE, NULL, 0,
            levels + 1, ARRAYSIZE(levels) - 1, D3D11_SDK_VERSION, &desc, &swap, &device, &level, &ctx);
    }
    if (FAILED(created)) ExitProcess(11);
    static const GUID texture2d = {0x6f15aaf2, 0xd208, 0x4e89, {0x9a, 0xb4, 0x48, 0x95, 0x35, 0xd3, 0x4f, 0x9c}};
    ID3D11Texture2D *surface = 0;
    ID3D11RenderTargetView *view = 0;
    if (FAILED(IDXGISwapChain_GetBuffer(swap, 0, &texture2d, (void **)&surface))) ExitProcess(12);
    if (FAILED(ID3D11Device_CreateRenderTargetView(device, (ID3D11Resource *)surface, NULL, &view))) ExitProcess(12);
    const ULONGLONG start = GetTickCount64();
    MSG msg;
    int presented = 0;
    while (IsWindow(window) && GetTickCount64() - start < 2200) {
        while (PeekMessageW(&msg, NULL, 0, 0, PM_REMOVE)) {
            TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
        if (!IsWindow(window)) break;
        const FLOAT color[4] = {0.04f, 0.62f, 0.51f, 1.f};
        ID3D11DeviceContext_ClearRenderTargetView(ctx, view, color);
        HRESULT result = IDXGISwapChain_Present(swap, 1, 0);
        if (FAILED(result)) ExitProcess(12);
        if (result == S_OK && !presented) {
            report_gpu(device, level);
            presented = 1;
        }
        Sleep(16);
    }
    if (IsWindow(window)) DestroyWindow(window);
    ExitProcess(presented ? 0 : 13);
}
