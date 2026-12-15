# Pure Roc 0.1.0 extern interface + offline test stub for `/vendor/ag-grid-community.mjs`.
# `roc-forge build` swaps this import directly for `/vendor/ag-grid-community.mjs` via `roc-forge.toml`!

import Js

AgGrid :: {}.{
    Module : [AllCommunity]
    GridApi : [MockGridApi]

    GridOptions : {
        rowModelType : Str,
        cacheBlockSize : U64,
        maxBlocksInCache : U64,
        animateRows : Bool,
        rowSelection : { mode : Str },
    }

    all_community_module : {} -> Module
    all_community_module = |{}| AllCommunity

    register_modules : List(Module) -> {}
    register_modules = |_| {}

    create_grid : Js.Val, GridOptions -> GridApi
    create_grid = |_, _| MockGridApi

    set_grid_option : GridApi, Str, Js.Val -> {}
    set_grid_option = |_, _, _| {}

    destroy : GridApi -> {}
    destroy = |_| {}
}
