// SPDX-FileCopyrightText: 2026 Enfour, Inc.
// SPDX-License-Identifier: AGPL-3.0-or-later

//! What the server itself writes around daily reports, in English and
//! Japanese. People and the AI write in any language.

/// The server's own words, in one language.
pub struct Words {
    pub title: &'static str,
    pub date: &'static str,
    pub ask: &'static str,
    pub due: &'static str,
    pub people: &'static str,
    pub questions: [&'static str; 3],
    pub done: &'static str,
    pub agents: &'static str,
    pub talked: &'static str,
    pub time: &'static str,
    pub next: &'static str,
    pub stuck: &'static str,
    pub nothing: &'static str,
    pub card: &'static str,
    pub written: &'static str,
    pub by_ai_seen: &'static str,
    pub by_ai_unseen: &'static str,
    pub by_list_unseen: &'static str,
    pub late_title: &'static str,
    pub late: &'static str,
    pub late_empty: &'static str,
}

const EN: Words = Words {
    title: "Daily reports",
    date: "%A %-d %B %Y",
    ask: "Reply to this post with your day. A draft made from what was recorded today, your agents' work included, is waiting for you; change it as you like. Only you see it until you send it.",
    due: "Due by",
    people: "Asked today",
    questions: ["What did I do today?", "What's next?", "Is anything in the way?"],
    done: "Work",
    agents: "What my agents did",
    talked: "Discussions",
    time: "Time",
    next: "Next",
    stuck: "In the way",
    nothing: "Nothing was recorded.",
    card: "Daily report",
    written: "Written",
    by_ai_seen: "By AI from what was recorded, then checked and sent by this person.",
    by_ai_unseen: "By AI from what was recorded, and sent by itself as this person chose. They may not have read it.",
    by_list_unseen: "A list of what was recorded, sent by itself as this person chose. They may not have read it.",
    late_title: "Your daily report is still open",
    late: "Your draft is ready. Read it, change it and send it, or say you have none today.",
    late_empty: "You chose to have it sent by itself, but nothing was recorded for you, so nothing was sent. Write a line yourself, or say you have none today.",
};

const JA: Words = Words {
    title: "日報",
    date: "%Y年%-m月%-d日",
    ask: "この投稿に返信して、今日の仕事を報告してください。今日の記録（あなたのエージェントの作業を含む）から作った下書きが用意されています。自由に直せます。送るまで、見えるのはあなただけです。",
    due: "締め切り",
    people: "今日の対象者",
    questions: ["今日やったこと", "次にやること", "困っていること"],
    done: "作業",
    agents: "エージェントの作業",
    talked: "話し合い",
    time: "時間",
    next: "次の予定",
    stuck: "止まっていること",
    nothing: "記録はありませんでした。",
    card: "日報",
    written: "作成",
    by_ai_seen: "記録をもとにAIが書き、本人が確認して送りました。",
    by_ai_unseen: "記録をもとにAIが書き、本人の設定により自動で送られました。本人が読んでいないことがあります。",
    by_list_unseen: "記録の一覧です。本人の設定により自動で送られました。本人が読んでいないことがあります。",
    late_title: "日報がまだ出ていません",
    late: "下書きができています。読んで、直して、送ってください。今日は報告なしとすることもできます。",
    late_empty: "自動で送る設定ですが、あなたの記録がなかったため送りませんでした。ひとこと書くか、今日は報告なしとしてください。",
};

pub fn words(language: &str) -> &'static Words {
    if language == "ja" || language.starts_with("ja-") {
        &JA
    } else {
        &EN
    }
}
