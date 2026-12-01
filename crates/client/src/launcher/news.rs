//! Home's news items: our own content, compiled in (no hosted feed: nothing is downloaded).

pub struct NewsItem {
    pub title: &'static str,
    pub date: &'static str,
    pub body: &'static str,
}

pub const NEWS: &[NewsItem] = &[
    NewsItem {
        title: "Welcome to OpenHL",
        date: "October 2026",
        body: "OpenHL is an open source client for Hogwarts Legacy: play the castle and grounds together, on servers anyone can host. It loads everything from your own copy of the game.",
    },
    NewsItem {
        title: "Host your own world",
        date: "October 2026",
        body: "Run openhl-server on your PC and your friends join at your address (UDP and TCP port 5000). Server plugins add commands, chat features and events.",
    },
    NewsItem {
        title: "Talk to each other",
        date: "October 2026",
        body: "Press Enter to chat. Voice chat is push-to-talk on V and is relayed through the server to players near you. Settings > Voice changes the key or turns it off.",
    },
];
