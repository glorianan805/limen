/* Displayed clear-only control: no staging copy, Map or readback. */
static unsigned window_keys, window_resizes;
static LRESULT CALLBACK present_window_proc(HWND window, UINT message, WPARAM wparam, LPARAM lparam)
{
    if (message == WM_KEYDOWN && wparam == VK_SPACE) { ++window_keys; return 0; }
    if (message == WM_SIZE) ++window_resizes;
    if (message == WM_DESTROY) PostQuitMessage(0);
    return DefWindowProcW(window, message, wparam, lparam);
}

static int present_window(void)
{
    ID3D12Device *device = NULL;
    ID3D12CommandQueue *queue = NULL;
    ID3D12CommandAllocator *allocator = NULL;
    ID3D12GraphicsCommandList *list = NULL;
    ID3D12DescriptorHeap *heap = NULL;
    ID3D12Fence *fence = NULL;
    ID3D12Resource *buffer = NULL;
    IDXGIFactory4 *factory = NULL;
    IDXGISwapChain1 *swap = NULL;
    IDXGISwapChain3 *swap3 = NULL;
    HWND window = NULL;
    HANDLE event = NULL;
    HINSTANCE instance = GetModuleHandleW(NULL);
    WNDCLASSW cls = {.lpfnWndProc=present_window_proc, .hInstance=instance,
                    .lpszClassName=L"LimenD3D12ClearWindow"};
    D3D12_COMMAND_QUEUE_DESC qdesc = {.Type=D3D12_COMMAND_LIST_TYPE_DIRECT};
    D3D12_DESCRIPTOR_HEAP_DESC hdesc = {.Type=D3D12_DESCRIPTOR_HEAP_TYPE_RTV, .NumDescriptors=1};
    DXGI_SWAP_CHAIN_DESC1 desc = {.Width=640, .Height=360, .Format=DXGI_FORMAT_R8G8B8A8_UNORM,
        .SampleDesc={.Count=1}, .BufferUsage=DXGI_USAGE_RENDER_TARGET_OUTPUT,
        .BufferCount=2, .SwapEffect=DXGI_SWAP_EFFECT_FLIP_DISCARD};
    unsigned initial_keys, initial_resizes, width=0, height=0;
    char value[32];
    unsigned duration_ms=0, sync_interval=1;
    int input_sent=0;
    DWORD value_length;
    int status = 1;
    setvbuf(stdout, NULL, _IONBF, 0);
#define PRESENT_CHECK(call) do { if (failed(#call, (call))) goto done; } while (0)
    PRESENT_CHECK(D3D12CreateDevice(NULL, D3D_FEATURE_LEVEL_11_0, &IID_ID3D12Device, (void **)&device));
    PRESENT_CHECK(ID3D12Device_CreateCommandQueue(device, &qdesc, &IID_ID3D12CommandQueue, (void **)&queue));
    PRESENT_CHECK(ID3D12Device_CreateCommandAllocator(device, D3D12_COMMAND_LIST_TYPE_DIRECT, &IID_ID3D12CommandAllocator, (void **)&allocator));
    PRESENT_CHECK(ID3D12Device_CreateCommandList(device, 0, D3D12_COMMAND_LIST_TYPE_DIRECT, allocator, NULL, &IID_ID3D12GraphicsCommandList, (void **)&list));
    PRESENT_CHECK(ID3D12GraphicsCommandList_Close(list));
    PRESENT_CHECK(ID3D12Device_CreateDescriptorHeap(device, &hdesc, &IID_ID3D12DescriptorHeap, (void **)&heap));
    PRESENT_CHECK(ID3D12Device_CreateFence(device, 0, D3D12_FENCE_FLAG_NONE, &IID_ID3D12Fence, (void **)&fence));
    event = CreateEventW(NULL, FALSE, FALSE, NULL);
    if (!event || !RegisterClassW(&cls)) goto done;
    window = CreateWindowW(cls.lpszClassName, L"Limen D3D12 clear qualification", WS_OVERLAPPEDWINDOW,
                          CW_USEDEFAULT, CW_USEDEFAULT, 640, 400, NULL, NULL, instance, NULL);
    if (!window) goto done;
    ShowWindow(window, SW_SHOW);
    PRESENT_CHECK(CreateDXGIFactory2(0, &IID_IDXGIFactory4, (void **)&factory));
    PRESENT_CHECK(IDXGIFactory4_CreateSwapChainForHwnd(factory, (IUnknown *)queue, window, &desc, NULL, NULL, &swap));
    PRESENT_CHECK(IDXGISwapChain1_QueryInterface(swap, &IID_IDXGISwapChain3, (void **)&swap3));
    initial_keys=window_keys; initial_resizes=window_resizes;
    value_length=GetEnvironmentVariableA("LIMEN_PRESENT_WINDOW_MS", value, sizeof(value));
    if (value_length >= sizeof(value)) goto done;
    if (value_length) {
        unsigned requested=0;
        if (sscanf(value, "%u", &requested) != 1 || requested > 7200000) goto done;
        duration_ms=requested;
    }
    value_length=GetEnvironmentVariableA("LIMEN_PRESENT_SYNC", value, sizeof(value));
    if (value_length >= sizeof(value)) goto done;
    if (value_length) {
        if (!strcmp(value, "0")) sync_interval=0;
        else if (strcmp(value, "1")) goto done;
    }
    ULONGLONG start=GetTickCount64();
    unsigned frame=0;
    printf("LIMEN_D3D12_WINDOW_START:pid=%lu sync=%u duration_ms=%u\n",
           (unsigned long)GetCurrentProcessId(), sync_interval, duration_ms);
    for (; duration_ms ? GetTickCount64()-start<duration_ms : frame<180; ++frame) {
        MSG message;
        RECT rect;
        while (PeekMessageW(&message, NULL, 0, 0, PM_REMOVE)) {
            if (message.message == WM_QUIT) goto done;
            TranslateMessage(&message); DispatchMessageW(&message);
        }
        GetClientRect(window, &rect);
        /* A minimized window has no drawable area. The separate native WSI
         * negative control exercises invalid zero-size create requests. */
        if (!rect.right || !rect.bottom) { Sleep(16); continue; }
        if (width != (unsigned)rect.right || height != (unsigned)rect.bottom) {
            width=(unsigned)rect.right; height=(unsigned)rect.bottom;
            PRESENT_CHECK(IDXGISwapChain1_ResizeBuffers(swap, 0, width, height, DXGI_FORMAT_UNKNOWN, 0));
        }
        unsigned index=IDXGISwapChain3_GetCurrentBackBufferIndex(swap3);
        PRESENT_CHECK(IDXGISwapChain1_GetBuffer(swap, index, &IID_ID3D12Resource, (void **)&buffer));
        D3D12_CPU_DESCRIPTOR_HANDLE target=ID3D12DescriptorHeap_GetCPUDescriptorHandleForHeapStart(heap);
        ID3D12Device_CreateRenderTargetView(device, buffer, NULL, target);
        PRESENT_CHECK(ID3D12CommandAllocator_Reset(allocator));
        PRESENT_CHECK(ID3D12GraphicsCommandList_Reset(list, allocator, NULL));
        D3D12_RESOURCE_BARRIER barrier={.Type=D3D12_RESOURCE_BARRIER_TYPE_TRANSITION,
            .Transition={.pResource=buffer, .Subresource=D3D12_RESOURCE_BARRIER_ALL_SUBRESOURCES,
            .StateBefore=D3D12_RESOURCE_STATE_PRESENT, .StateAfter=D3D12_RESOURCE_STATE_RENDER_TARGET}};
        ID3D12GraphicsCommandList_ResourceBarrier(list, 1, &barrier);
        const float color[4]={0.1f, window_keys > initial_keys ? 0.8f : 0.2f, 0.3f, 1.0f};
        ID3D12GraphicsCommandList_ClearRenderTargetView(list, target, color, 0, NULL);
        barrier.Transition.StateBefore=D3D12_RESOURCE_STATE_RENDER_TARGET;
        barrier.Transition.StateAfter=D3D12_RESOURCE_STATE_PRESENT;
        ID3D12GraphicsCommandList_ResourceBarrier(list, 1, &barrier);
        PRESENT_CHECK(ID3D12GraphicsCommandList_Close(list));
        ID3D12CommandList *commands[]={(ID3D12CommandList *)list};
        ID3D12CommandQueue_ExecuteCommandLists(queue, 1, commands);
        PRESENT_CHECK(ID3D12CommandQueue_Signal(queue, fence, frame+1));
        PRESENT_CHECK(ID3D12Fence_SetEventOnCompletion(fence, frame+1, event));
        if (WaitForSingleObject(event, 10000) != WAIT_OBJECT_0) goto done;
        PRESENT_CHECK(IDXGISwapChain1_Present(swap, sync_interval, 0));
        ID3D12Resource_Release(buffer); buffer=NULL;
        /* SendInput targets the foreground window, not necessarily ours.
         * A successful call alone cannot clear the fixture's input gate. */
        if (frame >= 30 && !input_sent && GetForegroundWindow() == window) {
            INPUT input[2]={{0},{0}};
            input[0].type=INPUT_KEYBOARD; input[0].ki.wVk=VK_SPACE;
            input[1]=input[0]; input[1].ki.dwFlags=KEYEVENTF_KEYUP;
            if (SendInput(2, input, sizeof(INPUT)) != 2) goto done;
            input_sent=1;
            printf("LIMEN_D3D12_WINDOW_INPUT_SENT:frame=%u foreground=1\n", frame);
        }
        if (frame == 60) SetWindowPos(window, NULL, 0, 0, 800, 500, SWP_NOMOVE|SWP_NOZORDER);
        Sleep(16);
    }
    printf("LIMEN_D3D12_WINDOW_GATE:frames=%u sent=%d keys=%u resizes=%u foreground=%u\n",
           frame, input_sent, window_keys-initial_keys, window_resizes-initial_resizes,
           GetForegroundWindow() == window);
    if (!input_sent || window_keys <= initial_keys || window_resizes <= initial_resizes) goto done;
    printf("LIMEN_D3D12_WINDOW_OK:frames=%u keys=%u resizes=%u clear-only=1\n", frame, window_keys, window_resizes);
    status=0;
done:
    release_unknown((IUnknown **)&buffer); release_unknown((IUnknown **)&swap3);
    release_unknown((IUnknown **)&swap); release_unknown((IUnknown **)&factory);
    release_unknown((IUnknown **)&list); release_unknown((IUnknown **)&allocator);
    release_unknown((IUnknown **)&heap); release_unknown((IUnknown **)&fence);
    release_unknown((IUnknown **)&queue); release_unknown((IUnknown **)&device);
    if (window) DestroyWindow(window);
    UnregisterClassW(cls.lpszClassName, instance);
    if (event) CloseHandle(event);
    return status;
#undef PRESENT_CHECK
}
