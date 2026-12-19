module [init, update, merge, evaluate]

init = |{}| { sum_w: 0.0, sum_w_excess: 0.0 }

update = |st, port_ret, bench_ret, weight|
    if weight <= 0.0 {
        st
    } else {
        {
            sum_w: st.sum_w + weight,
            sum_w_excess: st.sum_w_excess + (weight * (port_ret - bench_ret)),
        }
    }

merge = |a, b| {
    sum_w: a.sum_w + b.sum_w,
    sum_w_excess: a.sum_w_excess + b.sum_w_excess,
}

evaluate = |st|
    if st.sum_w == 0.0 { 0.0 } else { st.sum_w_excess / st.sum_w }
