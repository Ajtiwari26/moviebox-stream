import type { ASSImage } from '../util.ts';
export interface AtlasItem {
    img: ASSImage;
    packW?: number;
    sourceKey: string | 0;
    x: number;
    y: number;
    layer: number;
}
export declare class CanvasRendererBase {
    canvas: OffscreenCanvas;
    _scheduledResize?: {
        width: number;
        height: number;
    };
    colorMatrix: Float32Array;
    constructor(canvas: OffscreenCanvas);
    static isSupported<T extends CanvasRendererBase>(this: new (canvas: OffscreenCanvas) => T, canvas: OffscreenCanvas): T | undefined;
    resizeCanvas(width: number, height: number): void;
    applyScheduledResize(): {
        width: number;
        height: number;
    } | undefined;
    packAtlas(items: AtlasItem[], width: number, padding?: number, anyPage?: boolean, height?: number): number;
    destroy(): void;
}
