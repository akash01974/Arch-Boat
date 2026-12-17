import RFB from '@novnc/novnc';

// noVNC 1.7 has no public lossless switch. Filter only the initial and
// renegotiated encoding lists, preserving cursor, resize and clipboard support.
// Both local servers support lossless ZRLE, with raw rectangles as a fallback.
const lossy = new Set([7 /* Tight with JPEG */, 21 /* JPEG */, 50 /* H.264 */]);
const advertise = RFB.messages.clientEncodings;
RFB.messages.clientEncodings = (socket, encodings) => {
  advertise(socket, encodings.filter(id => !lossy.has(id)));
};

export default RFB;
