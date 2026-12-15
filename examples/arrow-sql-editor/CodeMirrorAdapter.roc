# 100% Pure Roc 0.1.0 CodeMirror 6 SQL editor wiring — zero hand-written JS!

import CodeMirror
import Js

CodeMirrorAdapter :: {}.{
    EditorHandle : {
        view : CodeMirror.EditorView,
        lang_compartment : CodeMirror.Compartment,
    }

    EditorCallbacks : {
        on_run : Str -> {},
        on_explain : Str -> {},
        on_format : {} -> {},
        on_cursor : U64, U64 -> {},
    }

    encode_uri : Str -> Str
    encode_uri = |s| Js.encode_uri(s)

    mount_sql_editor : Js.Val, Str, EditorCallbacks -> EditorHandle
    mount_sql_editor = |parent_el, initial_doc, { on_run, on_explain, on_format, on_cursor }| {
        lang_compartment = CodeMirror.new_compartment({})
        custom_keys = [
            {
                key: "Mod-Enter",
                run: |v| {
                    _ = on_run(CodeMirror.doc_to_str(CodeMirror.view_doc(v)))
                    True
                },
            },
            {
                key: "Mod-Shift-Enter",
                run: |v| {
                    _ = on_explain(CodeMirror.doc_to_str(CodeMirror.view_doc(v)))
                    True
                },
            },
            {
                key: "Shift-Alt-f",
                run: |_| {
                    _ = on_format({})
                    True
                },
            },
        ]
        all_keys =
            custom_keys
                .concat(CodeMirror.close_brackets_keymap({}))
                .concat(CodeMirror.completion_keymap({}))
                .concat(CodeMirror.default_keymap({}))
                .concat(CodeMirror.history_keymap({}))

        cursor_ext = CodeMirror.update_listener_of(|upd| {
            if CodeMirror.update_selection_set(upd) or CodeMirror.update_doc_changed(upd) {
                head = CodeMirror.update_head(upd)
                line = CodeMirror.line_at(CodeMirror.update_doc(upd), head)
                col = head - CodeMirror.line_from(line) + 1
                _ = on_cursor(CodeMirror.line_number(line), col)
                {}
            } else {
                {}
            }
        })

        highlight = CodeMirror.highlight_style_define([
            { tag: CodeMirror.tag_keyword({}), color: "light-dark(#cf222e, #ff7b72)", fontWeight: "600" },
            { tag: CodeMirror.tag_string({}), color: "light-dark(#0a3069, #a5d6ff)", fontWeight: "400" },
            { tag: CodeMirror.tag_number({}), color: "light-dark(#0550ae, #79c0ff)", fontWeight: "400" },
        ])

        sql_ext = CodeMirror.compartment_of(
            lang_compartment,
            CodeMirror.sql({ dialect: CodeMirror.postgresql({}), upperCaseKeywords: True }),
        )

        state = CodeMirror.state_create({
            doc: initial_doc,
            extensions: [
                CodeMirror.keymap_of(all_keys),
                cursor_ext,
                CodeMirror.line_numbers({}),
                CodeMirror.highlight_active_line_gutter({}),
                CodeMirror.highlight_active_line({}),
                CodeMirror.draw_selection({}),
                CodeMirror.line_wrapping({}),
                CodeMirror.history({}),
                CodeMirror.bracket_matching({}),
                CodeMirror.close_brackets({}),
                CodeMirror.autocompletion({}),
                CodeMirror.placeholder("SELECT ... FROM trades t JOIN venues v ON t.venue = v.venue"),
                sql_ext,
                CodeMirror.syntax_highlighting(highlight),
            ],
        })
        view = CodeMirror.new_editor_view({ state: state, parent: parent_el })
        { view, lang_compartment }
    }

    replace_doc : CodeMirror.EditorView, Str -> {}
    replace_doc = |view, next_sql| {
        len = CodeMirror.doc_len(CodeMirror.view_doc(view))
        CodeMirror.view_dispatch(view, { changes: { from: 0, to: len, insert: next_sql } })
    }

    destroy_editor : CodeMirror.EditorView -> {}
    destroy_editor = |view| CodeMirror.view_destroy(view)
}
