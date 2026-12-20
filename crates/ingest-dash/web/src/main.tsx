import { render } from 'preact';
import '@fontsource/jetbrains-mono/latin-400.css';
import '@fontsource/jetbrains-mono/latin-500.css';
import './tokens.css';
import './app.css';
import { App } from './app';

render(<App />, document.getElementById('app')!);
