"""NumPy signal operations for template preparation and older native libraries."""
from functools import lru_cache
import numpy as np
from numpy.lib.stride_tricks import sliding_window_view


def onset(s, pole=.98):
    out = np.empty_like(s, dtype=np.float64)
    state = np.zeros(len(s))
    for i in range(s.shape[1]):
        out[:, i] = s[:, i]+state
        state = pole*out[:, i]-s[:, i]
    return out[:-1]


def resample(y, up, down, axis, taps):
    """Centered FIR, accumulated in input order in bounded output blocks."""
    x = np.moveaxis(y, axis, 0)
    h = np.asarray(taps)*up
    half = (len(h)-1)//2
    count = (len(x)*up+down-1)//down
    out = np.zeros((count,)+x.shape[1:], dtype=np.result_type(h, x))
    for start in range(0, count, 16384):
        block = out[start:start+16384]
        centers = (start+np.arange(len(block)))*down+half
        first = (centers-len(h)+up)//up
        for j in range((len(h)+up-1)//up):
            idx = first+j
            k = centers-idx*up
            valid = (idx >= 0) & (idx < len(x)) & (k >= 0)
            block[valid] += x[idx[valid]]*h[k[valid]].reshape((-1,)+(1,)*(x.ndim-1))
    return np.moveaxis(out, 0, axis)


def sections(x, sos, steady=False):
    out = np.array(x, dtype=float, copy=True)
    level = out[0] if steady else 0.
    for b0,b1,b2,_,a1,a2 in sos.tolist():
        dc = level*(b0+b1+b2)/(1+a1+a2)
        z0, z1 = dc-b0*level, b2*level-a2*dc
        level = dc
        for i, v in enumerate(out.tolist()):
            y = b0*v+z0
            z0, z1 = b1*v-a1*y+z1, b2*v-a2*y
            out[i] = y
    return out


def police_filter(rate):
    """Fourth-order Butterworth prototype, bandpass transform and bilinear map."""
    low, high = np.tan(np.pi*np.array([300., min(3500., .45*rate)])/rate)
    if not 0 < low < high:
        raise ValueError('Invalid police sample rate')
    poles = []
    for angle in (5*np.pi/8, 7*np.pi/8):
        for p in np.roots([1., -(high-low)*np.exp(1j*angle), low*high]):
            poles.append((1+p)/(1-p))
    sos = np.array([[1., 2. if p.real < 0 else -2., 1., 1., -2*p.real, abs(p)**2]
                    for p in sorted(poles, key=abs)])
    # Two pairs of zeros at each of +1 and -1, unity gain at band center.
    sos[:, 1] = [2., 2., -2., -2.]
    z = np.exp(-2j*np.arctan(np.sqrt(low*high)))
    basis = np.array([1, z, z*z])
    sos[0, :3] *= abs(np.prod((sos[:, 3:]@basis)/(sos[:, :3]@basis)))
    return sos


def correlate(x, ref):
    if len(x) < len(ref):
        return correlate(ref, x)[::-1]
    size = 1 << (len(x)+len(ref)-2).bit_length()
    spec = np.fft.rfft(x, size)*np.fft.rfft(ref[::-1], size)
    return np.fft.irfft(spec, size)[len(ref)-1:len(x)].copy()


@lru_cache(maxsize=4)
def cosine_basis(width):
    n = np.arange(width)
    basis = np.cos((np.pi/width)*n[:, None]*(n+.5))*np.sqrt(2./width)
    basis[0] /= np.sqrt(2.)
    return basis


def neighborhood(x, width, axis, mode='symmetric'):
    pad = [(0,0)]*x.ndim
    pad[axis] = (width//2, width//2)
    return sliding_window_view(np.pad(x, pad, mode=mode), width, axis=axis)


def stft(x, hop):
    """Centered 512-point periodic Hann frames, padded to a whole hop."""
    window = np.hanning(513)[:-1].astype(x.dtype)
    pad = [(0,0)]*(x.ndim-1)+[(256, 256+(-x.shape[-1])%hop)]
    frames = sliding_window_view(np.pad(x, pad), 512, axis=-1)[..., ::hop, :]
    return np.fft.rfft(frames*window, axis=-1).swapaxes(-1,-2)/256


def istft(spec, hop):
    frames = np.fft.irfft(spec.T, n=512)*256
    window = np.hanning(513)[:-1].astype(frames.dtype)
    out = np.zeros(512+hop*(len(frames)-1), frames.dtype)
    norm = np.zeros_like(out)
    for i, frame in enumerate(frames):
        region = slice(i*hop, i*hop+512)
        out[region] += window*frame
        norm[region] += window*window
    return out[256:-256]/norm[256:-256]


def box_mean(x):
    return sliding_window_view(np.pad(x, 1, mode='symmetric'), (3,3)).mean((-2,-1), dtype=float)
