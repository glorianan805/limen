; Top-level Position interface matching Zink (no gl_PerVertex block).
; SPIR-V
; Version: 1.0
; Generator: Khronos Glslang Reference Front End; 11
; Bound: 67
; Schema: 0
               OpCapability Geometry
               OpCapability TransformFeedback
          %1 = OpExtInstImport "GLSL.std.450"
               OpMemoryModel Logical GLSL450
               OpEntryPoint Geometry %main "main" %gl_in %x %y %z %nx %NORMAL %ny %nz
               OpExecutionMode %main Xfb
               OpExecutionMode %main Triangles
               OpExecutionMode %main Invocations 1
               OpExecutionMode %main OutputTriangleStrip
               OpExecutionMode %main OutputVertices 3
               OpSource GLSL 450
               OpName %main "main"
               OpName %vertex "vertex"
               OpName %position "position"
               OpName %gl_PerVertex "gl_PerVertex"
               OpMemberName %gl_PerVertex 0 "gl_Position"
               OpName %gl_in "gl_in"
               OpName %x "x"
               OpName %y "y"
               OpName %z "z"
               OpName %nx "nx"
               OpName %NORMAL "NORMAL"
               OpName %ny "ny"
               OpName %nz "nz"
               OpDecorate %x Location 0
               OpDecorate %x Component 0
               OpDecorate %x Offset 0
               OpDecorate %x XfbBuffer 0
               OpDecorate %x XfbStride 24
               OpDecorate %y Location 0
               OpDecorate %y Component 1
               OpDecorate %y Offset 4
               OpDecorate %y XfbBuffer 0
               OpDecorate %y XfbStride 24
               OpDecorate %z Location 0
               OpDecorate %z Component 2
               OpDecorate %z Offset 8
               OpDecorate %z XfbBuffer 0
               OpDecorate %z XfbStride 24
               OpDecorate %nx Location 0
               OpDecorate %nx Component 3
               OpDecorate %nx Offset 12
               OpDecorate %nx XfbBuffer 0
               OpDecorate %nx XfbStride 24
               OpDecorate %NORMAL Location 1
               OpDecorate %gl_in BuiltIn Position
               OpDecorate %ny Location 1
               OpDecorate %ny Component 0
               OpDecorate %ny Offset 16
               OpDecorate %ny XfbBuffer 0
               OpDecorate %ny XfbStride 24
               OpDecorate %nz Location 1
               OpDecorate %nz Component 1
               OpDecorate %nz Offset 20
               OpDecorate %nz XfbBuffer 0
               OpDecorate %nz XfbStride 24
       %void = OpTypeVoid
          %3 = OpTypeFunction %void
        %int = OpTypeInt 32 1
%_ptr_Function_int = OpTypePointer Function %int
      %int_0 = OpConstant %int 0
      %int_3 = OpConstant %int 3
       %bool = OpTypeBool
      %float = OpTypeFloat 32
    %v4float = OpTypeVector %float 4
%_ptr_Function_v4float = OpTypePointer Function %v4float
%gl_PerVertex = OpTypeStruct %v4float
       %uint = OpTypeInt 32 0
     %uint_3 = OpConstant %uint 3
%_arr_gl_PerVertex_uint_3 = OpTypeArray %v4float %uint_3
%_ptr_Input__arr_gl_PerVertex_uint_3 = OpTypePointer Input %_arr_gl_PerVertex_uint_3
      %gl_in = OpVariable %_ptr_Input__arr_gl_PerVertex_uint_3 Input
%_ptr_Input_v4float = OpTypePointer Input %v4float
%_ptr_Output_float = OpTypePointer Output %float
          %x = OpVariable %_ptr_Output_float Output
     %uint_0 = OpConstant %uint 0
%_ptr_Function_float = OpTypePointer Function %float
          %y = OpVariable %_ptr_Output_float Output
     %uint_1 = OpConstant %uint 1
          %z = OpVariable %_ptr_Output_float Output
     %uint_2 = OpConstant %uint 2
         %nx = OpVariable %_ptr_Output_float Output
    %v3float = OpTypeVector %float 3
%_arr_v3float_uint_3 = OpTypeArray %v3float %uint_3
%_ptr_Input__arr_v3float_uint_3 = OpTypePointer Input %_arr_v3float_uint_3
     %NORMAL = OpVariable %_ptr_Input__arr_v3float_uint_3 Input
%_ptr_Input_float = OpTypePointer Input %float
         %ny = OpVariable %_ptr_Output_float Output
         %nz = OpVariable %_ptr_Output_float Output
      %int_1 = OpConstant %int 1
       %main = OpFunction %void None %3
          %5 = OpLabel
     %vertex = OpVariable %_ptr_Function_int Function
   %position = OpVariable %_ptr_Function_v4float Function
               OpStore %vertex %int_0
               OpBranch %10
         %10 = OpLabel
               OpLoopMerge %12 %13 None
               OpBranch %14
         %14 = OpLabel
         %15 = OpLoad %int %vertex
         %18 = OpSLessThan %bool %15 %int_3
               OpBranchConditional %18 %11 %12
         %11 = OpLabel
         %29 = OpLoad %int %vertex
         %31 = OpAccessChain %_ptr_Input_v4float %gl_in %29
         %32 = OpLoad %v4float %31
               OpStore %position %32
         %37 = OpAccessChain %_ptr_Function_float %position %uint_0
         %38 = OpLoad %float %37
               OpStore %x %38
         %41 = OpAccessChain %_ptr_Function_float %position %uint_1
         %42 = OpLoad %float %41
               OpStore %y %42
         %45 = OpAccessChain %_ptr_Function_float %position %uint_2
         %46 = OpLoad %float %45
               OpStore %z %46
         %52 = OpLoad %int %vertex
         %54 = OpAccessChain %_ptr_Input_float %NORMAL %52 %uint_0
         %55 = OpLoad %float %54
               OpStore %nx %55
         %57 = OpLoad %int %vertex
         %58 = OpAccessChain %_ptr_Input_float %NORMAL %57 %uint_1
         %59 = OpLoad %float %58
               OpStore %ny %59
         %61 = OpLoad %int %vertex
         %62 = OpAccessChain %_ptr_Input_float %NORMAL %61 %uint_2
         %63 = OpLoad %float %62
               OpStore %nz %63
               OpEmitVertex
               OpBranch %13
         %13 = OpLabel
         %64 = OpLoad %int %vertex
         %66 = OpIAdd %int %64 %int_1
               OpStore %vertex %66
               OpBranch %10
         %12 = OpLabel
               OpEndPrimitive
               OpReturn
               OpFunctionEnd
