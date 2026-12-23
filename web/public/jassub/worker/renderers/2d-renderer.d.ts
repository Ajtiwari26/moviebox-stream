import { CanvasRendererBase } from './canvas-base.ts';
import type { ASSImage } from '../util.ts';
export declare class Canvas2DRenderer extends CanvasRendererBase {
    ctx: OffscreenCanvasRenderingContext2D;
    bufferCtx: OffscreenCanvasRenderingContext2D;
    bufferCanvas: OffscreenCanvas;
    colorTable: Uint32Array<ArrayBuffer>;
    pagePixels: Uint32Array<ArrayBuffer>;
    pageImageData: ImageData;
    constructor(canvas: OffscreenCanvas);
    setColorConversion(matrix: Float32Array): void;
    render(images: ASSImage[], heap: Uint8Array): void;
    destroy(): void;
}
