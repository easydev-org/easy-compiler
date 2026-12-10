// DB definition (types defined once)
table Account {
  id: i64 primary key,
  owner: str,
  balance: i64 not null,
  email: str? unique,
}
