-- Runs once, when the postgres volume is first initialized.
-- Pyloros gets its own role and database, separate from rustdrive's.
CREATE ROLE pyloros LOGIN PASSWORD 'pyloros';
CREATE DATABASE pyloros OWNER pyloros;
