; Top-level Position interface, matching Zink NIR output (no gl_PerVertex block).
; SPIR-V
; Version: 1.0
; Generator: Khronos Glslang Reference Front End; 11
; Bound: 30
; Schema: 0
               OpCapability Shader
          %1 = OpExtInstImport "GLSL.std.450"
               OpMemoryModel Logical GLSL450
               OpEntryPoint Vertex %main "main" %POSITION %position %NORMAL %normal %_
               OpSource GLSL 450
               OpName %main "main"
               OpName %POSITION "POSITION"
               OpName %position "position"
               OpName %NORMAL "NORMAL"
               OpName %normal "normal"
               OpName %gl_PerVertex "gl_PerVertex"
               OpMemberName %gl_PerVertex 0 "gl_Position"
               OpName %_ ""
               OpDecorate %POSITION Location 0
               OpDecorate %_ BuiltIn Position
               OpDecorate %position Location 0
               OpDecorate %NORMAL Location 1
               OpDecorate %normal Location 1
       %void = OpTypeVoid
          %3 = OpTypeFunction %void
      %float = OpTypeFloat 32
    %v3float = OpTypeVector %float 3
%_ptr_Output_v3float = OpTypePointer Output %v3float
   %POSITION = OpVariable %_ptr_Output_v3float Output
%_ptr_Input_v3float = OpTypePointer Input %v3float
   %position = OpVariable %_ptr_Input_v3float Input
     %NORMAL = OpVariable %_ptr_Output_v3float Output
     %normal = OpVariable %_ptr_Input_v3float Input
    %v4float = OpTypeVector %float 4
%gl_PerVertex = OpTypeStruct %v4float
%_ptr_Output_gl_PerVertex = OpTypePointer Output %v4float
          %_ = OpVariable %_ptr_Output_gl_PerVertex Output
        %int = OpTypeInt 32 1
      %int_0 = OpConstant %int 0
    %float_1 = OpConstant %float 1
       %main = OpFunction %void None %3
          %5 = OpLabel
         %12 = OpLoad %v3float %position
               OpStore %POSITION %12
         %15 = OpLoad %v3float %normal
               OpStore %NORMAL %15
         %22 = OpLoad %v3float %position
         %24 = OpCompositeExtract %float %22 0
         %25 = OpCompositeExtract %float %22 1
         %26 = OpCompositeExtract %float %22 2
         %27 = OpCompositeConstruct %v4float %24 %25 %26 %float_1
         %29 = OpCopyObject %_ptr_Output_gl_PerVertex %_
               OpStore %29 %27
               OpReturn
               OpFunctionEnd
