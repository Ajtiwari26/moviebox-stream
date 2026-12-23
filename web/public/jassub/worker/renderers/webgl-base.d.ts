import { CanvasRendererBase } from './canvas-base.ts';
import type { ASSImage } from '../util.ts';
export declare const MAX_ATLAS_SCREENS = 128;
export declare const ATLAS_IDLE_MS = 20000;
export declare function atlasPosition(x: number, y: number, layer: number): number;
export declare abstract class WebGLRendererBase<T extends WebGLRenderingContext | WebGL2RenderingContext> extends CanvasRendererBase {
    gl: T;
    program: WebGLProgram;
    u_resolution: WebGLUniformLocation | null;
    u_colorMatrix: WebGLUniformLocation | null;
    u_colorOffset: WebGLUniformLocation | null;
    ctrl: AbortController;
    constructor(canvas: OffscreenCanvas);
    abstract _initGL(): void;
    abstract render(images: ASSImage[], heap: Uint8Array): void;
    abstract destroy(): void;
    createProgram(vertexSource: string, fragmentSource: string): void;
    createShader(type: number, source: string): WebGLShader;
    setColorConversion(matrix: Float32Array): void;
    beginFrame(images: ASSImage[]): boolean;
    applyCommonState(textureUniform: WebGLUniformLocation | null): void;
}
