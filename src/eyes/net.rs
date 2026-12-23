//! The interpreter lives in `shadowroom-reference`, so test builds can optimize it.
pub(crate) use shadowroom_reference::net::*;

#[cfg(test)]
mod tests {
    use super::*;

    fn window(k: usize, s: usize, padding: Padding) -> Window {
        Window {
            kh: k,
            kw: k,
            sh: s,
            sw: s,
            dh: 1,
            dw: 1,
            padding,
            ceil: false,
        }
    }

    #[test]
    fn dense_and_depthwise_convolutions_match_a_direct_sum() {
        // 3×3 input, 2 channels; one 2×2 dense filter to 1 channel, valid padding.
        let x = Tensor::new(3, 3, 2, (0..18).map(|v| v as f32).collect()).unwrap();
        let mut weights = vec![0.; 2 * 2 * 2];
        // [kh][kw][ic][oc]: tap (0,0) ic0 = 1, tap (1,1) ic1 = 2
        weights[0] = 1.;
        weights[(3 * 2) + 1] = 2.;
        let conv = Conv {
            window: window(2, 1, Padding::Explicit([0; 4])),
            in_c: 2,
            out_c: 1,
            weights,
            bias: vec![0.5],
            depthwise: false,
            act: Act::None,
        };
        let out = conv2d(&conv, &x).unwrap();
        assert_eq!((out.h, out.w, out.c), (2, 2, 1));
        // out(0,0) = x(0,0,0)*1 + x(1,1,1)*2 + 0.5 = 0 + 9*2 + 0.5
        assert_eq!(out.data[0], 18.5);
        let depthwise = Conv {
            window: window(3, 2, Padding::Same),
            in_c: 2,
            out_c: 2,
            weights: vec![1.; 9 * 2],
            bias: vec![0., 0.],
            depthwise: true,
            act: Act::Relu,
        };
        let out = conv2d(&depthwise, &x).unwrap();
        assert_eq!((out.h, out.w), (2, 2));
        // SAME 3×3 stride 2 on 3×3: total pad 2, top/left 1. Centre-of-(0,0)
        // window sums x(0..2, 0..2) per channel.
        let sum0: f32 = [0., 2., 6., 8.].iter().sum();
        assert_eq!(out.data[0], sum0);
    }

    #[test]
    fn pooling_padding_upsampling_and_reshape_keep_layout() {
        let x = Tensor::new(2, 2, 1, vec![1., 4., 3., 2.]).unwrap();
        let pooled = max_pool(&window(2, 2, Padding::Explicit([0; 4])), &x).unwrap();
        assert_eq!(pooled.data, vec![4.]);
        let up = upsample(&x, 2);
        assert_eq!(up.data[..4], [1., 1., 4., 4.]);
        let padded = pad(&x, &[[0, 0], [0, 0], [1, 1]]);
        assert_eq!(padded.c, 3);
        assert_eq!(padded.data[..3], [0., 1., 0.]);
        let flat = reshape(&x, &[Some(1), None, Some(2)]).unwrap();
        assert_eq!((flat.h, flat.w, flat.c), (1, 2, 2));
        assert_eq!(flat.data, x.data);
        let p = prelu(&Tensor::new(1, 1, 2, vec![-2., 3.]).unwrap(), &[0.5, 0.5]).unwrap();
        assert_eq!(p.data, vec![-1., 3.]);
    }
}
