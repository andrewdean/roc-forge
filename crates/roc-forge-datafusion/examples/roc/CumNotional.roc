module [eval_partition]

eval_partition = |vals| {
    var $acc = 0.0
    var $out = []
    for v in vals {
        $acc = $acc + v
        $out = List.append($out, $acc)
    }
    $out
}
