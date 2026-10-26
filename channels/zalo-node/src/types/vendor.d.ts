// Local declarations for the three untyped runtime dependencies.
// Signatures cover exactly the call sites the bridge uses.

declare module "qrcode" {
  export interface QRCodeToBufferOptions {
    type?: "png" | "svg" | "utf8";
    width?: number;
    margin?: number;
    errorCorrectionLevel?: "L" | "M" | "Q" | "H";
  }
  export function toBuffer(
    text: string,
    options?: QRCodeToBufferOptions,
  ): Promise<Buffer>;
}

declare module "pngjs" {
  export interface PNGImage {
    data: Buffer | Uint8Array;
    width: number;
    height: number;
  }
  export class PNG {
    static sync: {
      read(buffer: Buffer | Uint8Array): PNGImage;
      write(png: PNGImage): Buffer;
    };
  }
}

declare module "jsqr" {
  export interface QRCodeResult {
    data: string;
    location?: unknown;
  }
  export default function jsQR(
    data: Uint8ClampedArray,
    width: number,
    height: number,
  ): QRCodeResult | null;
}
