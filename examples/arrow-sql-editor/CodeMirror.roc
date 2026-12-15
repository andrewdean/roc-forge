# Pure Roc 0.1.0 extern interface + offline test stub for `/vendor/codemirror-sql.mjs`.
# `roc-forge build` swaps this import directly for `/vendor/codemirror-sql.mjs` via `roc-forge.toml`!

import Js

CodeMirror :: {}.{
    Extension : [Ext]
    KeyBinding : { key : Str, run : EditorView -> Bool }
    Dialect : [PgDialect]
    Tag : [KwTag, StrTag, NumTag]
    Compartment : [MockCompartment]
    EditorState : [MockState]
    EditorView : [MockView]
    Doc : { text : Str }
    LineInfo : { number : U64, from : U64 }
    ViewUpdate : { doc_changed : Bool, selection_set : Bool, head : U64, doc : Doc }
    HighlightStyle : [MockStyle]

    new_compartment : {} -> Compartment
    new_compartment = |{}| MockCompartment

    new_editor_view : { state : EditorState, parent : Js.Val } -> EditorView
    new_editor_view = |_| MockView

    state_create : { doc : Str, extensions : List(Extension) } -> EditorState
    state_create = |_| MockState

    keymap_of : List(KeyBinding) -> Extension
    keymap_of = |_| Ext

    update_listener_of : (ViewUpdate -> {}) -> Extension
    update_listener_of = |_| Ext

    highlight_style_define : List({ tag : Tag, color : Str, fontWeight : Str }) -> HighlightStyle
    highlight_style_define = |_| MockStyle

    line_wrapping : {} -> Extension
    line_wrapping = |{}| Ext

    postgresql : {} -> Dialect
    postgresql = |{}| PgDialect

    close_brackets_keymap : {} -> List(KeyBinding)
    close_brackets_keymap = |{}| []

    completion_keymap : {} -> List(KeyBinding)
    completion_keymap = |{}| []

    default_keymap : {} -> List(KeyBinding)
    default_keymap = |{}| []

    history_keymap : {} -> List(KeyBinding)
    history_keymap = |{}| []

    tag_keyword : {} -> Tag
    tag_keyword = |{}| KwTag

    tag_string : {} -> Tag
    tag_string = |{}| StrTag

    tag_number : {} -> Tag
    tag_number = |{}| NumTag

    line_numbers : {} -> Extension
    line_numbers = |{}| Ext

    highlight_active_line_gutter : {} -> Extension
    highlight_active_line_gutter = |{}| Ext

    highlight_active_line : {} -> Extension
    highlight_active_line = |{}| Ext

    draw_selection : {} -> Extension
    draw_selection = |{}| Ext

    history : {} -> Extension
    history = |{}| Ext

    bracket_matching : {} -> Extension
    bracket_matching = |{}| Ext

    close_brackets : {} -> Extension
    close_brackets = |{}| Ext

    autocompletion : {} -> Extension
    autocompletion = |{}| Ext

    placeholder : Str -> Extension
    placeholder = |_| Ext

    sql : { dialect : Dialect, upperCaseKeywords : Bool } -> Extension
    sql = |_| Ext

    syntax_highlighting : HighlightStyle -> Extension
    syntax_highlighting = |_| Ext

    compartment_of : Compartment, Extension -> Extension
    compartment_of = |_, _| Ext

    view_dispatch : EditorView, { changes : { from : U64, to : U64, insert : Str } } -> {}
    view_dispatch = |_, _| {}

    view_destroy : EditorView -> {}
    view_destroy = |_| {}

    view_doc : EditorView -> Doc
    view_doc = |_| { text: "" }

    doc_to_str : Doc -> Str
    doc_to_str = |d| d.text

    doc_len : Doc -> U64
    doc_len = |d| d.text.to_utf8().len()

    update_doc_changed : ViewUpdate -> Bool
    update_doc_changed = |u| u.doc_changed

    update_selection_set : ViewUpdate -> Bool
    update_selection_set = |u| u.selection_set

    update_head : ViewUpdate -> U64
    update_head = |u| u.head

    update_doc : ViewUpdate -> Doc
    update_doc = |u| u.doc

    line_at : Doc, U64 -> LineInfo
    line_at = |_, _| { number: 1, from: 0 }

    line_number : LineInfo -> U64
    line_number = |l| l.number

    line_from : LineInfo -> U64
    line_from = |l| l.from
}
