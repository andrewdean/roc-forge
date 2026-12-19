module [generate]

generate = |max_tier| {
    var $i = 1
    var $rows = []
    while $i <= max_tier {
        label = if $i == 1 { "AAA" } else if $i == 2 { "AA" } else if $i == 3 { "BBB" } else { "HY" }
        $rows = List.append($rows, { tier_id: $i, rating_label: label })
        $i = $i + 1
    }
    $rows
}
